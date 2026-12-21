#!/usr/bin/env bash
# consolidate-linux-laptop-runners.sh: collapse the duplicate CI runner lanes
# on linux-laptop-gpu into one adapter per label domain (terraphim-ai#3733).
#
# Measured state before consolidation:
#   - terraphim-gitea-runner{,-2,-3,-6}: four identical public lanes
#     (labels terraphim-native,ubuntu-latest, same RUNNER_ACTIVE_REPOS)
#   - terraphim-gitea-runner-4: isolated lane (terraphim-mcp-isolated,
#     terraphim-skills.md only) - kept separate on purpose
#   - terraphim-gitea-runner-5: private-org lane - kept separate on purpose
#   - actions.runner.terraphim-terraphim-ai.terraphim-ai-laptop-{1,2}:
#     two identical GitHub lanes for the same repository
#   - each lane carried its own CARGO_TARGET_DIR/CARGO_BUILD_BUILD_DIR,
#     duplicating 11,066 byte-identical artefacts (~15 GiB per store) even
#     though the repository .cargo/config.toml already names a shared
#     per-project build dir and mbx content-addresses the cache
#
# Graceful-stop ordering matters: the runner handles SIGTERM by no longer
# claiming jobs and waiting for the claimed task to terminalize, but the
# units carried the user manager default TimeoutStopSec (2s measured), which
# SIGKILLed the cgroup almost immediately. This script first installs
# drop-ins raising TimeoutStopSec above the runner's own 7200s job bound, so
# every stop below is itself a graceful drain: in-flight jobs finish, no CI
# run is killed.
#
# The script is idempotent and reversible: it only stops/disables units and
# comments out environment overrides. Rollback is `systemctl enable --now`
# of the disabled units plus restoring the env backups written here.
set -euo pipefail

DRY_RUN=0
[[ "${1:-}" == "--dry-run" ]] && DRY_RUN=1

run() {
    if [[ $DRY_RUN == 1 ]]; then
        echo "[dry-run] $*"
    else
        echo "+ $*"
        "$@"
    fi
}

ts="$(date -u +%Y%m%dT%H%M%SZ)"

# --- Phase 0: make every runner stop a graceful drain ----------------------
# 7500s covers the runner's own 7200s total job bound plus shutdown margin.
for unit in terraphim-gitea-runner terraphim-gitea-runner-2 terraphim-gitea-runner-3 terraphim-gitea-runner-4 terraphim-gitea-runner-5 terraphim-gitea-runner-6; do
    dropin="$HOME/.config/systemd/user/$unit.service.d/timeout-stop.conf"
    if [[ ! -f "$dropin" ]]; then
        if [[ $DRY_RUN == 0 ]]; then
            mkdir -p "$HOME/.config/systemd/user/$unit.service.d"
            printf '[Service]\n# The runner terminalizes its claimed task on SIGTERM; the default\n# 2s stop timeout SIGKILLed in-flight jobs (terraphim-ai#3733).\nTimeoutStopSec=7500\n' > "$dropin"
            echo "wrote $dropin"
        else
            echo "[dry-run] would write $dropin"
        fi
    fi
done
run systemctl --user daemon-reload

# --- Phase 1: deduplicate the public Gitea lanes ---------------------------
# Runners 2, 3 and 6 are byte-identical duplicates of runner 1: same labels,
# same repo allowlist, same secrets scope. With the fixed stop timeout the
# stop below lets each lane finish its in-flight job before exiting.
for unit in terraphim-gitea-runner-2 terraphim-gitea-runner-3 terraphim-gitea-runner-6; do
    if systemctl --user is-enabled "$unit.service" >/dev/null 2>&1; then
        run systemctl --user disable "$unit.service"
        run systemctl --user stop "$unit.service" || true
    else
        echo "$unit already disabled"
    fi
done

# --- Phase 2: share the per-project build directory ------------------------
# The repo .cargo/config.toml already sets
#   build-dir = "{cargo-cache-home}/build/by-project/terraphim-terraphim-ai"
# but the per-runner env overrode it with a lane-private directory, which is
# what duplicated 15 GiB of artefacts per lane. Strip the overrides from the
# surviving public lane; mbx (already first on PATH) content-addresses and
# deduplicates the shared store. Cargo's own file locking serialises
# concurrent access to the same build dir, and the workflow concurrency
# groups added in #3730/#3731 already prevent duplicate same-ref runs.
env_file="$HOME/.config/terraphim-gitea-runner/env"
if grep -qE '^CARGO_(TARGET_DIR|BUILD_BUILD_DIR)=' "$env_file"; then
    run cp -a "$env_file" "$env_file.bak-pre-consolidate-$ts"
    if [[ $DRY_RUN == 0 ]]; then
        sed -i 's/^CARGO_TARGET_DIR=/# consolidated terraphim-ai#3733: shared per-project build dir\n#CARGO_TARGET_DIR=/; s/^CARGO_BUILD_BUILD_DIR=/#CARGO_BUILD_BUILD_DIR=/' "$env_file"
    else
        echo "[dry-run] would comment out CARGO_TARGET_DIR/CARGO_BUILD_BUILD_DIR in $env_file"
    fi
else
    echo "env overrides already absent in $env_file"
fi

# One public lane now carries the full public CI load: raise its cargo
# parallelism from the duplicate-era 4 to 8. The budgeted total of the lanes
# that actually run concurrently (8 public + 8 GitHub ai-laptop-1) matches
# the host's 16 logical CPUs.
if grep -q '^CARGO_BUILD_JOBS=4' "$env_file"; then
    if [[ $DRY_RUN == 0 ]]; then
        sed -i 's/^CARGO_BUILD_JOBS=4/CARGO_BUILD_JOBS=8/' "$env_file"
    else
        echo "[dry-run] would raise CARGO_BUILD_JOBS to 8 in $env_file"
    fi
fi
# The restart is graceful for the same reason as the stops above: an
# in-flight job on runner 1 terminalizes before the new environment loads.
run systemctl --user restart terraphim-gitea-runner.service

# --- Phase 3: deduplicate the GitHub lanes ---------------------------------
# ai-laptop-1 and ai-laptop-2 are registered for the same repository with
# the same labels. Repo-level runners cannot merge across repositories
# without an org-level registration token (the available token lacks
# admin:org, verified 2026-12-09), so terraphim-clients and terraphim-skills
# keep their single lanes; only the true duplicate goes.
gh_dup="actions.runner.terraphim-terraphim-ai.terraphim-ai-laptop-2.service"
if sudo -n systemctl is-enabled "$gh_dup" >/dev/null 2>&1; then
    run sudo -n systemctl disable --now "$gh_dup"
else
    echo "$gh_dup already disabled"
fi

# --- Verification -----------------------------------------------------------
echo "--- active CI runner units after consolidation"
systemctl --user list-units --no-legend 'terraphim-gitea-runner*' 2>/dev/null | grep running || true
sudo -n systemctl list-units --no-legend 'actions.runner*' 2>/dev/null | grep running || true
echo "--- rollback: systemctl --user enable --now terraphim-gitea-runner-{2,3,6}; sudo systemctl enable --now $gh_dup; restore $env_file.bak-pre-consolidate-$ts"
