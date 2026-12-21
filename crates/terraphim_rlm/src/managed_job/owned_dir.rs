//! Directories a managed run creates and may later remove.
//!
//! A run never removes a directory by pathname. [`OwnedDir::create_exclusive`] creates
//! the directory and captures its device and inode in one step; [`OwnedDir::remove`] is
//! the only way to delete it. Removal first renames the directory, without replacing
//! anything, to a quarantine name that no run can use (run ids never start with `.`),
//! verifies the moved directory is the one that was created, and only then removes it.
//! A directory installed at the path since creation is never deleted, and there is no
//! window between the identity check and the removal.
//!
//! Creation never exposes an unpinned directory at the run path: the directory is made
//! under a unique staging name, opened without following symlinks, identified from that
//! descriptor, and only then published to the run path by a rename that refuses to
//! replace anything.
//!
//! Threat model: this protects against accidental or concurrent collisions at a run's
//! path (another job, an operator, a stale directory). A process with the service's uid
//! that deliberately renames entries inside these private roots can delete them outright
//! and is out of scope.

use std::ffi::CString;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::state::DirIdentity;

static STAGING_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Proof that this run created the directory at `path`, pinned by its identity.
#[derive(Debug)]
pub struct OwnedDir {
    path: PathBuf,
    identity: DirIdentity,
}

impl OwnedDir {
    /// Creates `path` exclusively (an existing path is an `AlreadyExists` error) and pins
    /// the identity of the directory actually created, read from an open descriptor
    /// before the directory is published at `path`.
    pub fn create_exclusive(path: &Path) -> io::Result<Self> {
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        if fs::symlink_metadata(path).is_ok() {
            return Err(io::Error::from(io::ErrorKind::AlreadyExists));
        }
        let unique = format!(
            "{}-{}",
            std::process::id(),
            STAGING_COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let staging = parent.join(format!(".creating-{unique}"));
        fs::create_dir(&staging)?;
        let handle = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&staging)?;
        let metadata = handle.metadata()?;
        let identity = DirIdentity {
            dev: metadata.dev(),
            ino: metadata.ino(),
        };
        let staged = Self {
            path: staging,
            identity,
        };
        if let Err(error) = rename_no_replace(&staged.path, path) {
            let _ = staged.remove("staging", &unique);
            return Err(error);
        }
        let owned = Self {
            path: path.to_path_buf(),
            identity,
        };
        if !owned.matches(path) {
            return Err(io::Error::other("published directory identity changed"));
        }
        Ok(owned)
    }

    /// Re-establishes ownership from an identity recorded at creation.
    pub fn from_recorded(path: &Path, identity: DirIdentity) -> Self {
        Self {
            path: path.to_path_buf(),
            identity,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn identity(&self) -> DirIdentity {
        self.identity
    }

    fn matches(&self, path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok_and(|metadata| {
            metadata.is_dir()
                && !metadata.file_type().is_symlink()
                && metadata.dev() == self.identity.dev
                && metadata.ino() == self.identity.ino
        })
    }

    /// Removes the directory only if it is still the one this run created. `kind` keeps
    /// quarantine names distinct when roots are shared. An absent directory is success; a
    /// directory with another identity is moved back untouched; a failed removal is moved
    /// back for inspection.
    pub fn remove(&self, kind: &str, run_id: &str) -> Result<(), &'static str> {
        let Some(parent) = self.path.parent() else {
            return Err("path");
        };
        let quarantine = parent.join(format!(".removing-{kind}-{run_id}"));
        match rename_no_replace(&self.path, &quarantine) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err("quarantine"),
        }
        if !self.matches(&quarantine) {
            let _ = rename_no_replace(&quarantine, &self.path);
            return Err("identity");
        }
        if fs::remove_dir_all(&quarantine).is_err() {
            let _ = rename_no_replace(&quarantine, &self.path);
            return Err("remove");
        }
        Ok(())
    }
}

/// Renames without replacing an existing destination.
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    let from = CString::new(from.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let to = CString::new(to.as_os_str().as_bytes())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // A raw syscall, so targets whose libc lacks a renameat2 wrapper (musl) still build.
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        ) as libc::c_int
    };
    #[cfg(target_vendor = "apple")]
    let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    #[cfg(not(any(target_os = "linux", target_vendor = "apple")))]
    let result = {
        let _ = (&from, &to);
        return Err(io::Error::from(io::ErrorKind::Unsupported));
    };
    if result == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_the_created_directory_but_never_a_replacement() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("run-a");
        let owned = OwnedDir::create_exclusive(&path).unwrap();
        fs::write(path.join("partial"), b"extracted").unwrap();
        assert_eq!(owned.remove("source", "run-a"), Ok(()));
        assert!(fs::symlink_metadata(&path).is_err());
        assert_eq!(owned.remove("source", "run-a"), Ok(()), "absent is success");

        let path = root.path().join("run-b");
        let owned = OwnedDir::create_exclusive(&path).unwrap();
        let moved = root.path().join("moved-original");
        fs::rename(&path, &moved).unwrap();
        fs::create_dir(&path).unwrap();
        fs::write(path.join("marker"), b"foreign").unwrap();
        assert_eq!(owned.remove("source", "run-b"), Err("identity"));
        assert_eq!(fs::read(path.join("marker")).unwrap(), b"foreign");
        assert!(moved.is_dir());
        assert!(fs::symlink_metadata(root.path().join(".removing-source-run-b")).is_err());

        // An empty replacement is just as protected as a populated one.
        let path = root.path().join("run-c");
        let owned = OwnedDir::create_exclusive(&path).unwrap();
        fs::remove_dir(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert_eq!(owned.remove("source", "run-c"), Err("identity"));
        assert!(path.is_dir());
    }

    fn entries(root: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn create_exclusive_never_adopts_an_existing_path() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("run");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("marker"), b"existing").unwrap();
        let error = OwnedDir::create_exclusive(&path).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(path.join("marker")).unwrap(), b"existing");
        assert_eq!(
            entries(root.path()),
            vec!["run".to_string()],
            "no staging left"
        );
    }

    #[test]
    fn the_token_pins_the_published_directory_and_leaves_no_staging() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("run");
        let owned = OwnedDir::create_exclusive(&path).unwrap();
        let metadata = fs::symlink_metadata(&path).unwrap();
        assert!(metadata.is_dir() && !metadata.file_type().is_symlink());
        assert_eq!(
            owned.identity(),
            DirIdentity {
                dev: metadata.dev(),
                ino: metadata.ino()
            }
        );
        assert_eq!(entries(root.path()), vec!["run".to_string()]);
    }
}
