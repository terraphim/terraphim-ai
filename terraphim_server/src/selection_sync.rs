//! The role selection this server shares with every other Terraphim process
//! on the host (ADR-3756 revision 2, terraphim-ai#3756 comment 134090).
//!
//! The selected role lives in the selection store at
//! `<default_data_path>/selection` ([`terraphim_persistence::selection`]),
//! one record per field, not in the server's persisted Config: the CLI
//! (`terraphim-agent`) must see and change the same selection, and a
//! whole-Config rewrite for a role change lost concurrent edits of the other
//! fields. The selection takes precedence over `Config.selected_role`.
//!
//! - **Read.** [`sync_selected_role`] runs before every request. When the
//!   store names a configured role other than the in-memory one, it makes it
//!   the in-memory selection, so every handler sees the shared role.
//! - **Write.** `POST /config/selected_role` writes only the role record
//!   ([`SharedSelection::set_role`]). `POST /config` with a changed role
//!   writes the role record first and then persists the Config; if that
//!   fails, the record is put back ([`SharedSelection::restore`]) unless
//!   another process has chosen a role since.

use std::path::PathBuf;
use std::sync::Arc;

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use terraphim_persistence::selection::SelectionFile;
use terraphim_settings::DeviceSettings;
use terraphim_types::RoleName;

use crate::AppState;

/// Handle on the shared selection store; cheap to clone.
#[derive(Clone, Debug)]
pub struct SharedSelection {
    file: Option<Arc<SelectionFile>>,
}

impl SharedSelection {
    /// The selection stored in the directory `dir`.
    pub fn at(dir: PathBuf) -> Self {
        Self {
            file: Some(Arc::new(SelectionFile::new(dir))),
        }
    }

    /// No shared selection: the in-memory config is the only selection
    /// (the in-process test router, which has no settings file).
    pub fn disabled() -> Self {
        Self { file: None }
    }

    /// The selection named by the same settings file that storage uses
    /// (`TERRAPHIM_SETTINGS_PATH`, else the platform config directory):
    /// `<default_data_path>/selection`.
    pub fn from_settings_env() -> anyhow::Result<Self> {
        let settings_dir = std::env::var_os("TERRAPHIM_SETTINGS_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(DeviceSettings::default_config_path);
        let settings = DeviceSettings::load_from_env_and_file(Some(settings_dir))?;
        Ok(Self::at(terraphim_persistence::selection_dir(&settings)))
    }

    /// The selection directory, or `None` when disabled.
    pub fn path(&self) -> Option<PathBuf> {
        self.file.as_ref().map(|f| f.path().to_path_buf())
    }

    /// The host's selected role, or `None` when none is selected (or the
    /// selection is disabled).
    pub fn role(&self) -> std::io::Result<Option<String>> {
        match &self.file {
            None => Ok(None),
            Some(f) => f.role(),
        }
    }

    /// Selects `role` for the host and returns what [`Self::restore`] needs
    /// to undo it. Only the role record is written; the per-project choices
    /// are separate records and are not touched. A no-op returning `Ok(None)`
    /// when disabled.
    pub fn set_role(&self, role: &RoleName) -> std::io::Result<Option<RoleChange>> {
        let Some(f) = &self.file else {
            return Ok(None);
        };
        let before = f.role()?;
        let written = role.as_str().to_string();
        f.set_role(Some(&written))?;
        Ok(Some(RoleChange { before, written }))
    }

    /// Undoes [`Self::set_role`]: puts back the earlier role, or no role when
    /// there was none, but only while the role record still holds what
    /// `set_role` wrote. A role another process (the CLI) chose in the
    /// meantime is newer and is kept: on one field the last writer wins
    /// (ADR-3756). Returns whether the role was restored.
    ///
    /// Known limitation (owner decision, 2026-12-15; terraphim-ai#3775): the
    /// check and the restore are two separate operations. A role another
    /// process writes after the check and before the restore is overwritten
    /// with the earlier role. The window is one read, and it only opens when
    /// a Config save fails. It is not closed here because the plain-file
    /// selection store has, by design, no compare-and-swap and no lock: each
    /// record is replaced atomically on its own. #3775 records the possible
    /// later fixes.
    pub fn restore(&self, change: RoleChange) -> std::io::Result<bool> {
        let Some(f) = &self.file else {
            return Ok(false);
        };
        if f.role()?.as_deref() != Some(change.written.as_str()) {
            log::warn!(
                "the shared role selection in {} changed after this server wrote it; keeping the newer role",
                f.path().display()
            );
            return Ok(false);
        }
        f.set_role(change.before.as_deref())?;
        Ok(true)
    }
}

/// Why [`SharedSelection::commit_with_role`] failed.
#[derive(Debug)]
pub enum CommitError<E> {
    /// The role could not be written to the shared selection; nothing was
    /// persisted.
    Selection(std::io::Error),
    /// The persist step failed; the role was put back unless another process
    /// had chosen one since, with one known window (terraphim-ai#3775; see
    /// [`SharedSelection::restore`]).
    Persist(E),
}

impl SharedSelection {
    /// Writes `role` (when given) to the shared selection, then runs
    /// `persist`. If `persist` fails, the role is put back with
    /// [`Self::restore`], which keeps a role another process chose in
    /// between, except inside the restore's own window (terraphim-ai#3775).
    /// The selection is written first so that a failure there
    /// persists nothing (ADR-3756 revision 2).
    pub async fn commit_with_role<E, F>(
        &self,
        role: Option<&RoleName>,
        persist: F,
    ) -> Result<(), CommitError<E>>
    where
        F: std::future::Future<Output = Result<(), E>>,
    {
        let change = match role {
            Some(role) => self.set_role(role).map_err(CommitError::Selection)?,
            None => None,
        };
        if let Err(error) = persist.await {
            if let Some(change) = change
                && let Err(restore_error) = self.restore(change)
            {
                log::error!("Failed to restore the shared role selection: {restore_error}");
            }
            return Err(CommitError::Persist(error));
        }
        Ok(())
    }
}

/// What [`SharedSelection::set_role`] replaced and what it wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleChange {
    before: Option<String>,
    written: String,
}

/// Request middleware: adopt the shared selection before the handler runs.
/// A role the config does not define is ignored with a warning, and an
/// unreadable selection is logged and ignored, so a damaged record never
/// takes the server down.
pub async fn sync_selected_role(
    State(app_state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    match app_state.selection.role() {
        Ok(Some(role)) => {
            let role = RoleName::new(&role);
            let mut config = app_state.config_state.config.lock().await;
            if config.selected_role != role {
                if config.roles.contains_key(&role) {
                    log::info!("selected role `{role}` adopted from the shared selection");
                    config.selected_role = role;
                } else {
                    log::warn!(
                        "the shared selection names role `{role}`, which this server does not configure; keeping `{}`",
                        config.selected_role
                    );
                }
            }
        }
        Ok(None) => {}
        Err(e) => log::warn!("cannot read the shared role selection: {e}"),
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use terraphim_persistence::selection;

    fn hash(c: char) -> String {
        c.to_string().repeat(64)
    }

    #[test]
    fn set_role_writes_only_the_role_record() {
        let dir = tempfile::tempdir().unwrap();
        let sel_dir = selection::dir_in(dir.path());
        let cli = SelectionFile::new(sel_dir.clone());
        cli.set_project(&hash('a'), Some("Writer")).unwrap();
        let shared = SharedSelection::at(sel_dir.clone());

        shared.set_role(&RoleName::new("Rust Engineer")).unwrap();
        let now = selection::load(&sel_dir).unwrap().unwrap();
        assert_eq!(now.selected_role.as_deref(), Some("Rust Engineer"));
        assert_eq!(now.projects[&hash('a')].as_deref(), Some("Writer"));
    }

    #[test]
    fn restore_puts_back_the_earlier_role_when_nobody_wrote_since() {
        let dir = tempfile::tempdir().unwrap();
        let sel_dir = selection::dir_in(dir.path());
        SelectionFile::new(sel_dir.clone())
            .set_role(Some("Default"))
            .unwrap();
        let shared = SharedSelection::at(sel_dir.clone());

        let change = shared
            .set_role(&RoleName::new("Rust Engineer"))
            .unwrap()
            .unwrap();
        assert_eq!(shared.role().unwrap().as_deref(), Some("Rust Engineer"));

        assert!(shared.restore(change).unwrap());
        assert_eq!(shared.role().unwrap().as_deref(), Some("Default"));
    }

    #[test]
    fn restore_removes_a_role_this_server_created() {
        let dir = tempfile::tempdir().unwrap();
        let sel_dir = selection::dir_in(dir.path());
        let shared = SharedSelection::at(sel_dir.clone());

        let change = shared
            .set_role(&RoleName::new("Rust Engineer"))
            .unwrap()
            .unwrap();
        assert!(shared.restore(change).unwrap());
        assert_eq!(shared.role().unwrap(), None);
        assert_eq!(selection::load(&sel_dir).unwrap(), None);
    }

    #[test]
    fn restore_keeps_a_role_another_process_chose_after_the_server() {
        let dir = tempfile::tempdir().unwrap();
        let sel_dir = selection::dir_in(dir.path());
        let cli = SelectionFile::new(sel_dir.clone());
        cli.set_role(Some("Default")).unwrap();
        let shared = SharedSelection::at(sel_dir.clone());

        let change = shared
            .set_role(&RoleName::new("Rust Engineer"))
            .unwrap()
            .unwrap();
        // The CLI chooses a role while the server's config save is still in
        // progress, through the same store terraphim-agent uses.
        cli.set_role(Some("Terraphim Engineer")).unwrap();

        assert!(!shared.restore(change).unwrap());
        assert_eq!(
            shared.role().unwrap().as_deref(),
            Some("Terraphim Engineer")
        );
    }

    const CHILD_DIR: &str = "SELECTION_SYNC_TEST_DIR";
    const CHILD_ROLE: &str = "SELECTION_SYNC_TEST_ROLE";

    /// The other process in the test below: it chooses a role through the
    /// same persistence code `terraphim-agent` uses.
    #[test]
    #[ignore = "child process of a_role_chosen_by_another_process_during_a_failed_save_is_kept"]
    fn cli_role_writer_child() {
        let Ok(dir) = std::env::var(CHILD_DIR) else {
            return;
        };
        let role = std::env::var(CHILD_ROLE).expect("run by its parent");
        SelectionFile::new(PathBuf::from(dir))
            .set_role(Some(&role))
            .expect("write the role");
    }

    /// Runs [`cli_role_writer_child`] in a separate process and waits for it.
    fn choose_role_in_another_process(sel_dir: &std::path::Path, role: &str) {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "selection_sync::tests::cli_role_writer_child",
                "--ignored",
                "--test-threads=1",
            ])
            .env(CHILD_DIR, sel_dir)
            .env(CHILD_ROLE, role)
            .stdout(std::process::Stdio::null())
            .status()
            .expect("spawn the writer process");
        assert!(status.success(), "writer process failed: {status}");
    }

    /// A real save failure: a write into a read-only directory.
    #[cfg(unix)]
    fn failing_save(dir: &std::path::Path) -> std::io::Result<()> {
        std::fs::write(dir.join("server_config.json"), b"{}")
    }

    #[cfg(unix)]
    fn read_only_dir(root: &std::path::Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = root.join("read-only");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        dir
    }

    /// Q1 (terraphim-ai#3756): another process chooses a role between the
    /// server's role write and its failed save. Its newer choice is kept.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_role_chosen_by_another_process_during_a_failed_save_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let sel_dir = selection::dir_in(dir.path());
        SelectionFile::new(sel_dir.clone())
            .set_role(Some("Default"))
            .unwrap();
        let ro = read_only_dir(dir.path());
        let shared = SharedSelection::at(sel_dir.clone());

        let result = shared
            .commit_with_role(Some(&RoleName::new("Rust Engineer")), async {
                assert_eq!(
                    SelectionFile::new(sel_dir.clone())
                        .role()
                        .unwrap()
                        .as_deref(),
                    Some("Rust Engineer"),
                    "the role is written before the save"
                );
                choose_role_in_another_process(&sel_dir, "Terraphim Engineer");
                failing_save(&ro)
            })
            .await;
        assert!(
            matches!(result, Err(CommitError::Persist(_))),
            "the save must fail (is the test running as root?): {result:?}"
        );
        assert_eq!(
            shared.role().unwrap().as_deref(),
            Some("Terraphim Engineer")
        );
    }

    /// The counterpart: with no other writer, the failed save puts the
    /// earlier role back, so the test above shows the guard at work.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_save_puts_the_earlier_role_back() {
        let dir = tempfile::tempdir().unwrap();
        let sel_dir = selection::dir_in(dir.path());
        SelectionFile::new(sel_dir.clone())
            .set_role(Some("Default"))
            .unwrap();
        let ro = read_only_dir(dir.path());
        let shared = SharedSelection::at(sel_dir.clone());

        let result = shared
            .commit_with_role(Some(&RoleName::new("Rust Engineer")), async {
                failing_save(&ro)
            })
            .await;
        assert!(matches!(result, Err(CommitError::Persist(_))), "{result:?}");
        assert_eq!(shared.role().unwrap().as_deref(), Some("Default"));
    }

    #[test]
    fn disabled_selection_reads_nothing_and_writes_nothing() {
        let shared = SharedSelection::disabled();
        assert_eq!(shared.path(), None);
        assert_eq!(shared.role().unwrap(), None);
        assert_eq!(shared.set_role(&RoleName::new("X")).unwrap(), None);
    }
}
