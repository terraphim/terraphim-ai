//! Strict pinned-OpenSSH managed client. It has one route and no fallback.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use super::archive::{
    extract_evidence_archive, verify_evidence_directory, verify_no_spawn_evidence_directory,
};
use super::config::{Authentication, LocalManagedConfig};
use super::endpoint::CollectionHeader;
use super::protocol::{ManagedIdentity, ManagedResponse, RunRequest, SubmitRequest};
use crate::error::{RlmError, RlmResult};

#[derive(Clone, Debug)]
pub struct VerifiedCollection {
    pub response: ManagedResponse,
    pub archive_sha256: String,
    pub archive_path: PathBuf,
    pub evidence_directory: PathBuf,
}

#[derive(Clone, Debug)]
pub struct ManagedJobClient {
    config: LocalManagedConfig,
}

impl ManagedJobClient {
    pub fn new(config: LocalManagedConfig) -> RlmResult<Self> {
        config.validate()?;
        Ok(Self { config })
    }

    pub async fn identity(&self) -> RlmResult<ManagedIdentity> {
        let bytes = self.invoke("identity", Vec::new()).await?;
        let identity: ManagedIdentity = serde_json::from_slice(&bytes).map_err(protocol)?;
        if identity.worker_id != self.config.expected_worker_id
            || identity.hostname != self.config.expected_hostname
            || identity.user != self.config.expected_user
            || identity.uid != self.config.expected_uid
            || identity.executor_id != self.config.executor_id
            || identity.endpoint_revision != self.config.expected_endpoint_revision
            || identity.endpoint_sha256 != self.config.expected_endpoint_sha256
            || identity.remote_config_sha256 != self.config.expected_remote_config_sha256
            || identity.worker_revision != self.config.expected_worker_revision
            || identity.worker_sha256 != self.config.expected_worker_sha256
        {
            return Err(RlmError::ManagedIdentity {
                message: "remote identity mismatch".into(),
            });
        }
        Ok(identity)
    }

    pub async fn submit(
        &self,
        request: &SubmitRequest,
        source: &[u8],
    ) -> RlmResult<ManagedResponse> {
        if source.len() as u64 != request.binding.source_bytes {
            return Err(RlmError::ManagedProtocol {
                message: "source length mismatch".into(),
            });
        }
        // Every binding fact this client can know locally must describe the pinned route;
        // the endpoint cannot check the client-side host identity.
        let binding = &request.binding;
        let expected_host = super::protocol::host_identity_sha256(
            &self.config.expected_hostname,
            &self.config.expected_user,
            self.config.expected_uid,
            &self.config.expected_worker_id,
        );
        if binding.host_identity_sha256 != expected_host
            || binding.executor_id != self.config.executor_id
            || binding.endpoint_revision != self.config.expected_endpoint_revision
            || binding.endpoint_sha256 != self.config.expected_endpoint_sha256
            || binding.remote_config_sha256 != self.config.expected_remote_config_sha256
            || binding.worker_revision != self.config.expected_worker_revision
            || binding.worker_sha256 != self.config.expected_worker_sha256
        {
            return Err(RlmError::ManagedIdentity {
                message: "submit binding does not match the pinned route".into(),
            });
        }
        let mut input = serde_json::to_vec(request).map_err(protocol)?;
        input.push(b'\n');
        input.extend_from_slice(source);
        match self.invoke("submit", input).await {
            Ok(bytes) => parse_response(&bytes, request),
            Err(RlmError::ManagedTransport { message, .. }) => {
                Err(RlmError::ManagedAcceptanceUnknown {
                    run_id: request.binding.run_id.clone(),
                    diagnostic: message,
                })
            }
            Err(error) => Err(error),
        }
    }

    pub async fn status(&self, request: &RunRequest) -> RlmResult<ManagedResponse> {
        let bytes = self
            .invoke("status", serde_json::to_vec(request).map_err(protocol)?)
            .await?;
        parse_run_response(&bytes, request)
    }

    pub async fn cancel(&self, request: &RunRequest) -> RlmResult<ManagedResponse> {
        match self
            .invoke("cancel", serde_json::to_vec(request).map_err(protocol)?)
            .await
        {
            Ok(bytes) => parse_run_response(&bytes, request),
            Err(RlmError::ManagedTransport { .. }) => Err(RlmError::ManagedCancellationUnknown {
                run_id: request.run_id.clone(),
            }),
            Err(error) => Err(error),
        }
    }

    pub async fn collect(
        &self,
        request: &RunRequest,
        destination: &Path,
    ) -> RlmResult<VerifiedCollection> {
        let bytes = self
            .invoke("collect", serde_json::to_vec(request).map_err(protocol)?)
            .await?;
        let newline = bytes.iter().position(|b| *b == b'\n').ok_or_else(|| {
            RlmError::ManagedDeliveryVerification {
                message: "missing collection frame".into(),
            }
        })?;
        let header: CollectionHeader =
            serde_json::from_slice(&bytes[..newline]).map_err(protocol)?;
        let archive = &bytes[newline + 1..];
        if archive.len() as u64 != header.archive_bytes
            || super::protocol::sha256(archive) != header.archive_sha256
        {
            return Err(RlmError::ManagedDeliveryVerification {
                message: "collection archive mismatch".into(),
            });
        }
        if header.response.run_id != request.run_id
            || header.response.request_key != request.request_key
            || header.response.binding_sha256 != request.binding_sha256
        {
            return Err(RlmError::ManagedDeliveryVerification {
                message: "collection binding mismatch".into(),
            });
        }
        let evidence_directory = PathBuf::from(format!("{}.evidence", destination.display()));
        if destination.exists() || evidence_directory.exists() {
            return Err(RlmError::ManagedDeliveryVerification {
                message: "collection destination already exists".into(),
            });
        }
        let parent = destination.parent().unwrap_or_else(|| Path::new("."));
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(transport_io)?;
        let leaf = destination
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| RlmError::ManagedDeliveryVerification {
                message: "collection destination has no safe file name".into(),
            })?;
        let unique = ulid::Ulid::new();
        let evidence_stage = parent.join(format!(".{leaf}.{unique}.evidence.tmp"));
        let archive_stage = parent.join(format!(".{leaf}.{unique}.archive.tmp"));

        let verification = (|| {
            extract_evidence_archive(archive, &evidence_stage, self.config.max_response_bytes)?;
            if let Some(anchor) = header.response.completion_sha256.as_deref() {
                verify_evidence_directory(
                    &evidence_stage,
                    anchor,
                    &request.binding_sha256,
                    self.config.max_response_bytes,
                )?;
            } else if let Some(anchor) = header.response.terminal_sha256.as_deref() {
                verify_no_spawn_evidence_directory(
                    &evidence_stage,
                    anchor,
                    &request.binding_sha256,
                    self.config.max_response_bytes,
                )?;
            } else {
                return Err(RlmError::ManagedDeliveryVerification {
                    message: "collection response omitted terminal anchor".into(),
                });
            }
            Ok(())
        })();
        if let Err(error) = verification {
            let _ = std::fs::remove_dir_all(&evidence_stage);
            return Err(error);
        }

        let mut output = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&archive_stage)
            .await
            .map_err(transport_io)?;
        output.write_all(archive).await.map_err(transport_io)?;
        output.sync_all().await.map_err(transport_io)?;
        drop(output);
        if let Err(error) = std::fs::rename(&evidence_stage, &evidence_directory) {
            let _ = std::fs::remove_dir_all(&evidence_stage);
            let _ = std::fs::remove_file(&archive_stage);
            return Err(transport_io(error));
        }
        if let Err(error) = std::fs::rename(&archive_stage, destination) {
            let _ = std::fs::remove_dir_all(&evidence_directory);
            let _ = std::fs::remove_file(&archive_stage);
            return Err(transport_io(error));
        }
        Ok(VerifiedCollection {
            response: header.response,
            archive_sha256: header.archive_sha256,
            archive_path: destination.to_path_buf(),
            evidence_directory,
        })
    }

    async fn invoke(&self, operation: &str, input: Vec<u8>) -> RlmResult<Vec<u8>> {
        let argv = self.config.ssh_argv(operation)?;
        let mut command = Command::new(&self.config.ssh_binary);
        command
            .args(argv)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        command.env_clear().env("LANG", "C").env("LC_ALL", "C");
        if let Authentication::Agent { identity_agent, .. } = &self.config.authentication {
            command.env("SSH_AUTH_SOCK", identity_agent);
        }
        let mut child = command.spawn().map_err(transport_io)?;
        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| transport("missing ssh stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| transport("missing ssh stderr"))?;
        let max = self.config.max_response_bytes;
        let mut stdout_task = tokio::spawn(async move {
            let mut b = Vec::new();
            stdout.take(max + 1).read_to_end(&mut b).await.map(|_| b)
        });
        let mut stderr_task = tokio::spawn(async move {
            let mut b = Vec::new();
            stderr.take(65_537).read_to_end(&mut b).await.map(|_| b)
        });
        // One deadline bounds the whole SSH transaction: the request upload, the process
        // wait and both response drains. Neither a peer that stops consuming stdin nor a
        // descendant that keeps the response descriptors open after ssh exits can hold the
        // caller past the configured bound.
        let deadline =
            tokio::time::Instant::now() + Duration::from_millis(self.config.operation_timeout_ms);
        let transaction = async {
            if let Some(mut stdin) = stdin {
                stdin.write_all(&input).await?;
                stdin.shutdown().await?;
            }
            let status = child.wait().await?;
            let output = (&mut stdout_task).await.map_err(std::io::Error::other)??;
            let error = (&mut stderr_task).await.map_err(std::io::Error::other)??;
            Ok::<_, std::io::Error>((status, output, error))
        };
        let (status, output, error) = match tokio::time::timeout_at(deadline, transaction).await {
            Ok(result) => result.map_err(transport_io)?,
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                stdout_task.abort();
                stderr_task.abort();
                return Err(transport(
                    "ssh operation timed out; remote outcome is unknown",
                ));
            }
        };
        if output.len() as u64 > max {
            return Err(transport("bounded response exceeded"));
        }
        if !status.success() {
            return Err(RlmError::ManagedTransport {
                message: String::from_utf8_lossy(&error).into_owned(),
                acceptance_may_have_happened: operation == "submit",
            });
        }
        Ok(output)
    }
}

fn parse_response(bytes: &[u8], request: &SubmitRequest) -> RlmResult<ManagedResponse> {
    let response: ManagedResponse = serde_json::from_slice(bytes).map_err(protocol)?;
    if response.contract != super::protocol::CONTRACT
        || response.run_id != request.binding.run_id
        || response.request_key != request.binding.request_key
        || response.binding_sha256 != request.binding_sha256
    {
        return Err(RlmError::ManagedProtocol {
            message: "response binding mismatch".into(),
        });
    }
    Ok(response)
}
fn parse_run_response(bytes: &[u8], request: &RunRequest) -> RlmResult<ManagedResponse> {
    let response: ManagedResponse = serde_json::from_slice(bytes).map_err(protocol)?;
    if response.contract != super::protocol::CONTRACT
        || response.run_id != request.run_id
        || response.request_key != request.request_key
        || response.binding_sha256 != request.binding_sha256
    {
        return Err(RlmError::ManagedProtocol {
            message: "response binding mismatch".into(),
        });
    }
    Ok(response)
}
fn protocol(error: serde_json::Error) -> RlmError {
    RlmError::ManagedProtocol {
        message: error.to_string(),
    }
}
fn transport(message: impl Into<String>) -> RlmError {
    RlmError::ManagedTransport {
        message: message.into(),
        acceptance_may_have_happened: false,
    }
}
fn transport_io(error: std::io::Error) -> RlmError {
    transport(error.to_string())
}
