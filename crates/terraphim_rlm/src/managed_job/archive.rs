//! Bounded safe archives and anchored evidence verification.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};

use super::config::validate_relative_path;
use super::protocol::{
    Completion, EvidenceManifest, NO_SPAWN_TERMINAL_CONTRACT, NoSpawnTerminal, sha256,
};
use crate::error::{RlmError, RlmResult};

/// Verify and extract a source tar without links, devices, traversal, or duplicates into
/// `destination`, an empty directory the caller has created exclusively.
pub fn extract_source_archive(
    bytes: &[u8],
    expected_len: u64,
    expected_sha256: &str,
    destination: &Path,
    expansion_limit: u64,
) -> RlmResult<()> {
    if bytes.len() as u64 != expected_len {
        return Err(unsafe_archive("source length mismatch"));
    }
    let observed = sha256(bytes);
    if observed != expected_sha256 {
        return Err(RlmError::ManagedDigestMismatch {
            expected: expected_sha256.into(),
            observed,
        });
    }
    if fs::read_dir(destination)
        .map_err(io_error)?
        .next()
        .is_some()
    {
        return Err(unsafe_archive("source destination is not empty"));
    }
    let mut archive = tar::Archive::new(Cursor::new(bytes));
    let mut seen = BTreeSet::new();
    let mut expanded = 0_u64;
    for item in archive
        .entries()
        .map_err(|e| unsafe_archive(e.to_string()))?
    {
        let mut entry = item.map_err(|e| unsafe_archive(e.to_string()))?;
        let path = entry
            .path()
            .map_err(|e| unsafe_archive(e.to_string()))?
            .into_owned();
        validate_relative_path(&path)?;
        if path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(unsafe_archive("unsafe path component"));
        }
        if !seen.insert(path.clone()) {
            return Err(unsafe_archive("duplicate archive path"));
        }
        let kind = entry.header().entry_type();
        if !(kind.is_file() || kind.is_dir()) {
            return Err(unsafe_archive("links and special entries are forbidden"));
        }
        expanded = expanded
            .checked_add(entry.size())
            .ok_or_else(|| unsafe_archive("expansion overflow"))?;
        if expanded > expansion_limit {
            return Err(unsafe_archive("archive expansion limit exceeded"));
        }
        let target = destination.join(&path);
        if kind.is_dir() {
            fs::create_dir_all(&target).map_err(io_error)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(io_error)?;
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .map_err(io_error)?;
        std::io::copy(&mut entry, &mut output).map_err(io_error)?;
        output.sync_all().map_err(io_error)?;
    }
    Ok(())
}

/// Verify and safely extract a remotely collected evidence archive.
pub fn extract_evidence_archive(
    bytes: &[u8],
    destination: &Path,
    expansion_limit: u64,
) -> RlmResult<()> {
    fs::create_dir(destination).map_err(io_error)?;
    let mut archive = tar::Archive::new(Cursor::new(bytes));
    let mut seen = BTreeSet::new();
    let mut expanded = 0_u64;
    for item in archive
        .entries()
        .map_err(|e| unsafe_archive(e.to_string()))?
    {
        let mut entry = item.map_err(|e| unsafe_archive(e.to_string()))?;
        let path = entry
            .path()
            .map_err(|e| unsafe_archive(e.to_string()))?
            .into_owned();
        validate_relative_path(&path)?;
        if path
            .components()
            .any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(unsafe_archive("unsafe evidence path component"));
        }
        if !seen.insert(path.clone()) {
            return Err(unsafe_archive("duplicate evidence path"));
        }
        if !entry.header().entry_type().is_file() {
            return Err(unsafe_archive(
                "evidence archive may contain only regular files",
            ));
        }
        expanded = expanded
            .checked_add(entry.size())
            .ok_or_else(|| unsafe_archive("evidence expansion overflow"))?;
        if expanded > expansion_limit {
            return Err(unsafe_archive("evidence expansion limit exceeded"));
        }
        let target = destination.join(path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(io_error)?;
        }
        let mut output = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)
            .map_err(io_error)?;
        std::io::copy(&mut entry, &mut output).map_err(io_error)?;
        output.sync_all().map_err(io_error)?;
    }
    Ok(())
}

/// Verify the terminal-record -> completion -> manifest -> files digest chain.
pub fn verify_evidence_directory(
    directory: &Path,
    terminal_completion_sha256: &str,
    expected_binding: &str,
    max_bytes: u64,
) -> RlmResult<(Completion, EvidenceManifest)> {
    let completion_bytes = bounded_read(&directory.join("completion.json"), max_bytes)?;
    let observed_completion = sha256(&completion_bytes);
    if observed_completion != terminal_completion_sha256 {
        return Err(RlmError::ManagedDeliveryVerification {
            message: "completion anchor mismatch".into(),
        });
    }
    let completion: Completion = serde_json::from_slice(&completion_bytes)
        .map_err(|e| delivery(format!("invalid completion: {e}")))?;
    if completion.binding_sha256 != expected_binding {
        return Err(delivery("completion binding mismatch"));
    }
    let manifest_bytes = bounded_read(&directory.join("manifest.json"), max_bytes)?;
    let manifest: EvidenceManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| delivery(format!("invalid manifest: {e}")))?;
    if manifest.canonical_sha256() != completion.manifest_sha256 {
        return Err(delivery("manifest anchor mismatch"));
    }
    if manifest.binding_sha256 != expected_binding {
        return Err(delivery("manifest binding mismatch"));
    }
    verify_archive_file_set(directory, "completion.json", &manifest)?;
    verify_manifest_files(
        directory,
        &manifest,
        completion_bytes.len() as u64 + manifest_bytes.len() as u64,
        max_bytes,
    )?;
    Ok((completion, manifest))
}

/// Verify the terminal-record -> no-spawn terminal -> manifest -> files chain.
pub fn verify_no_spawn_evidence_directory(
    directory: &Path,
    terminal_sha256: &str,
    expected_binding: &str,
    max_bytes: u64,
) -> RlmResult<(NoSpawnTerminal, EvidenceManifest)> {
    let terminal_bytes = bounded_read(&directory.join("terminal.json"), max_bytes)?;
    if sha256(&terminal_bytes) != terminal_sha256 {
        return Err(delivery("no-spawn terminal anchor mismatch"));
    }
    let terminal: NoSpawnTerminal = serde_json::from_slice(&terminal_bytes)
        .map_err(|e| delivery(format!("invalid no-spawn terminal: {e}")))?;
    if terminal.contract != NO_SPAWN_TERMINAL_CONTRACT
        || terminal.binding_sha256 != expected_binding
        || terminal.worker_started
        || terminal.worker_pid.is_some()
        || terminal.worker_pgid.is_some()
        || terminal.wait_result.is_some()
    {
        return Err(delivery("invalid no-spawn terminal invariants"));
    }
    let manifest_bytes = bounded_read(&directory.join("manifest.json"), max_bytes)?;
    let manifest: EvidenceManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| delivery(format!("invalid manifest: {e}")))?;
    if manifest.canonical_sha256() != terminal.manifest_sha256
        || manifest.binding_sha256 != expected_binding
        || manifest.wait_result.is_some()
    {
        return Err(delivery("no-spawn manifest anchor mismatch"));
    }
    verify_archive_file_set(directory, "terminal.json", &manifest)?;
    verify_manifest_files(
        directory,
        &manifest,
        terminal_bytes.len() as u64 + manifest_bytes.len() as u64,
        max_bytes,
    )?;
    Ok((terminal, manifest))
}

fn verify_archive_file_set(
    directory: &Path,
    terminal_name: &str,
    manifest: &EvidenceManifest,
) -> RlmResult<()> {
    let mut expected =
        BTreeSet::from([PathBuf::from(terminal_name), PathBuf::from("manifest.json")]);
    expected.extend(
        manifest
            .entries
            .iter()
            .filter(|entry| entry.presence == "present")
            .map(|entry| PathBuf::from(&entry.name)),
    );
    let mut pending = vec![directory.to_path_buf()];
    while let Some(parent) = pending.pop() {
        for item in fs::read_dir(&parent).map_err(io_error)? {
            let item = item.map_err(io_error)?;
            let metadata = item.metadata().map_err(io_error)?;
            if metadata.is_dir() {
                pending.push(item.path());
                continue;
            }
            if !metadata.is_file() {
                return Err(delivery("extracted evidence contains a special file"));
            }
            let relative = item
                .path()
                .strip_prefix(directory)
                .map_err(|_| delivery("evidence path escaped extraction root"))?
                .to_path_buf();
            if !expected.remove(&relative) {
                return Err(delivery(format!(
                    "undeclared evidence archive file: {}",
                    relative.display()
                )));
            }
        }
    }
    if expected.is_empty() {
        Ok(())
    } else {
        Err(delivery("evidence archive omitted a declared file"))
    }
}

fn verify_manifest_files(
    directory: &Path,
    manifest: &EvidenceManifest,
    mut total: u64,
    max_bytes: u64,
) -> RlmResult<()> {
    let mut names = BTreeSet::new();
    for entry in &manifest.entries {
        validate_relative_path(Path::new(&entry.name))?;
        if !names.insert(entry.name.as_str()) {
            return Err(delivery("duplicate manifest entry"));
        }
        if entry.presence != "present" {
            continue;
        }
        let bytes = bounded_read(&directory.join(&entry.name), entry.bytes.min(max_bytes))?;
        total = total
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| delivery("evidence size overflow"))?;
        if total > max_bytes {
            return Err(delivery("evidence byte limit exceeded"));
        }
        if bytes.len() as u64 != entry.bytes || sha256(&bytes) != entry.sha256 {
            return Err(delivery(format!("evidence mismatch: {}", entry.name)));
        }
    }
    Ok(())
}

/// Build a deterministic tar with stable order and metadata.
pub fn deterministic_tar(directory: &Path, names: &[String], max_bytes: u64) -> RlmResult<Vec<u8>> {
    let mut sorted = names.to_vec();
    sorted.sort();
    sorted.dedup();
    let mut bytes = Vec::new();
    {
        let mut builder = tar::Builder::new(&mut bytes);
        builder.mode(tar::HeaderMode::Deterministic);
        let mut total = 0_u64;
        for name in sorted {
            validate_relative_path(Path::new(&name))?;
            let data = bounded_read(&directory.join(&name), max_bytes)?;
            total = total
                .checked_add(data.len() as u64)
                .ok_or_else(|| delivery("archive overflow"))?;
            if total > max_bytes {
                return Err(delivery("archive limit exceeded"));
            }
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o600);
            header.set_mtime(0);
            header.set_uid(0);
            header.set_gid(0);
            header.set_cksum();
            builder
                .append_data(&mut header, name, Cursor::new(data))
                .map_err(io_error)?;
        }
        builder.finish().map_err(io_error)?;
    }
    Ok(bytes)
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> RlmResult<()> {
    let parent = path
        .parent()
        .ok_or_else(|| delivery("output has no parent"))?;
    fs::create_dir_all(parent).map_err(io_error)?;
    let temp = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().unwrap_or_default().to_string_lossy(),
        std::process::id()
    ));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(io_error)?;
    f.write_all(bytes).map_err(io_error)?;
    f.sync_all().map_err(io_error)?;
    fs::rename(temp, path).map_err(io_error)
}

fn bounded_read(path: &Path, max_bytes: u64) -> RlmResult<Vec<u8>> {
    let file = fs::File::open(path).map_err(io_error)?;
    if file.metadata().map_err(io_error)?.len() > max_bytes {
        return Err(delivery("file exceeds bound"));
    }
    let mut bytes = Vec::new();
    file.take(max_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() as u64 > max_bytes {
        return Err(delivery("file exceeds bound"));
    }
    Ok(bytes)
}
fn unsafe_archive(message: impl Into<String>) -> RlmError {
    RlmError::ManagedUnsafeArchive {
        message: message.into(),
    }
}
fn delivery(message: impl Into<String>) -> RlmError {
    RlmError::ManagedDeliveryVerification {
        message: message.into(),
    }
}
fn io_error(error: std::io::Error) -> RlmError {
    delivery(error.to_string())
}
