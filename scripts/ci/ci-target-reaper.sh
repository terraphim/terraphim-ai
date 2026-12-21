#!/usr/bin/env bash
# ci-target-reaper: retention policy for per-PR/per-agent CI build dirs in
# /var/tmp/alex-i3670 on linux-laptop-gpu. Refs #3736.
#
# Policy:
#   ci-prNNNN-* dirs: reap only when the Gitea PR NNNN in terraphim-ai is
#     closed (merged or not) AND nothing inside the tree was modified in the
#     last 24h AND no process references the tree. Open/unknown PR or API
#     failure: skip with a logged reason.
#   every other entry: reap only when nothing inside was modified in the
#     last 72h AND no process references it. Anything in doubt: skip.
#
# Never touches anything outside REAP_ROOT. A flock prevents concurrent runs.
# Every decision is appended to ~/.local/state/ci-target-reaper.log.
#
# Usage: ci-target-reaper.sh [--dry-run]
# Env:   REAP_ROOT (/var/tmp/alex-i3670) GITEA_REPO (terraphim/terraphim-ai)
#        PR_MIN_AGE_HOURS (24) OTHER_MIN_AGE_HOURS (72)
set -uo pipefail

DRY_RUN=0
[ "${1:-}" = "--dry-run" ] && DRY_RUN=1

REAP_ROOT=${REAP_ROOT:-/var/tmp/alex-i3670}
GITEA_REPO=${GITEA_REPO:-terraphim/terraphim-ai}
GITEA_URL=${GITEA_URL:-https://git.terraphim.cloud}
PR_MIN_AGE_HOURS=${PR_MIN_AGE_HOURS:-24}
OTHER_MIN_AGE_HOURS=${OTHER_MIN_AGE_HOURS:-72}
LOG=$HOME/.local/state/ci-target-reaper.log
mkdir -p "$(dirname "$LOG")"

exec 9>"$HOME/.local/state/ci-target-reaper.lock"
flock -n 9 || { echo "$(date -Is) another run holds the lock" | tee -a "$LOG"; exit 0; }

log() { printf '%s %s\n' "$(date -Is)" "$*" | tee -a "$LOG"; }

# Gitea token: prefer the terraphim env file, fall back to the runner env.
token() {
  if [ -z "${GITEA_TOKEN:-}" ] && [ -f "$HOME/.config/terraphim/gitea.env" ]; then
    # shellcheck disable=SC1091
    . "$HOME/.config/terraphim/gitea.env" 2>/dev/null || true
  fi
  if [ -z "${GITEA_TOKEN:-}" ]; then
    GITEA_TOKEN=$(grep '^GITEA_TOKEN=' "$HOME/.config/terraphim-gitea-runner/env" 2>/dev/null | head -1 | cut -d= -f2)
  fi
  printf '%s' "${GITEA_TOKEN:-}"
}
TOKEN=$(token)
if [ -z "$TOKEN" ]; then
  log "FATAL: no Gitea token available; cannot evaluate PR state, aborting run"
  exit 1
fi

# in_use PATH: true when any process references the tree (open file or cwd
# inside it). fuser on the root alone misses compilers holding inner files,
# so scan /proc cwds as well, capped for speed.
in_use() {
  local p="$1" pid cwd
  for pid in /proc/[0-9]*; do
    cwd=$(readlink "$pid/cwd" 2>/dev/null) || continue
    case "$cwd" in "$p"|"$p"/*) return 0 ;; esac
  done
  if command -v fuser >/dev/null 2>&1; then
    fuser -s "$p" 2>/dev/null && return 0
    # shellcheck disable=SC2086
    fuser -s "$p"/* 2>/dev/null && return 0
  fi
  return 1
}

# fresh_within PATH HOURS: true when anything inside the tree is newer than HOURS.
fresh_within() {
  local newest
  newest=$(find "$1" -mmin "-$((60 * $2))" -print -quit 2>/dev/null)
  [ -n "$newest" ]
}

# pr_state NNNN: prints "closed", "open", or "unknown" for the PR in GITEA_REPO.
# Pulls endpoint 404s for plain issues, so fall back to the issues endpoint;
# either way only "closed" is ever reapable.
pr_state() {
  local n=$1 resp
  resp=$(curl -sf -m 15 -H "Authorization: token $TOKEN" \
    "$GITEA_URL/api/v1/repos/$GITEA_REPO/pulls/$n" 2>/dev/null)
  if [ -z "$resp" ]; then
    resp=$(curl -sf -m 15 -H "Authorization: token $TOKEN" \
      "$GITEA_URL/api/v1/repos/$GITEA_REPO/issues/$n" 2>/dev/null)
  fi
  if [ -z "$resp" ]; then
    echo unknown
    return
  fi
  echo "$resp" | jq -r '.state // "unknown"' 2>/dev/null | grep -qx closed && echo closed || {
    echo "$resp" | jq -r '.state // "unknown"' 2>/dev/null | grep -qx open && echo open || echo unknown
  }
}

reaped_bytes=0
skipped=0
reaped=0

reap() {
  local p=$1 reason=$2 size
  size=$(du -sb "$p" 2>/dev/null | cut -f1)
  size=${size:-0}
  if [ "$DRY_RUN" = 1 ]; then
    log "DRY-RUN would reap $p ($((size / 1024 / 1024)) MiB): $reason"
  else
    if rm -rf --one-file-system -- "$p" 2>>"$LOG"; then
      log "REAPED $p ($((size / 1024 / 1024)) MiB): $reason"
    else
      log "ERROR rm failed for $p; leaving in place"
      skipped=$((skipped + 1))
      return
    fi
  fi
  reaped=$((reaped + 1))
  reaped_bytes=$((reaped_bytes + size))
}

log "run start (dry-run=$DRY_RUN) root=$REAP_ROOT"

[ -d "$REAP_ROOT" ] || { log "root $REAP_ROOT missing; nothing to do"; exit 0; }

shopt -s nullglob
declare -A PR_CACHE=()
for entry in "$REAP_ROOT"/*; do
  [ -e "$entry" ] || continue
  base=$(basename "$entry")

  # Never touch non-directories or symlinks; only real dirs are reapable.
  if [ ! -d "$entry" ] || [ -L "$entry" ]; then
    log "skip $base: not a plain directory"
    skipped=$((skipped + 1))
    continue
  fi

  # Hard exclusion: never reap anything referenced by a running process.
  if in_use "$entry"; then
    log "skip $base: referenced by a running process"
    skipped=$((skipped + 1))
    continue
  fi

  if [[ "$base" =~ ^ci-pr([0-9]+) ]]; then
    n=${BASH_REMATCH[1]}
    state=${PR_CACHE[$n]:-}
    if [ -z "$state" ]; then
      state=$(pr_state "$n")
      PR_CACHE[$n]=$state
    fi
    if [ "$state" != closed ]; then
      log "skip $base: PR $GITEA_REPO#$n state=$state (only closed PRs are reapable)"
      skipped=$((skipped + 1))
      continue
    fi
    if fresh_within "$entry" "$PR_MIN_AGE_HOURS"; then
      log "skip $base: PR #$n closed but tree modified within ${PR_MIN_AGE_HOURS}h"
      skipped=$((skipped + 1))
      continue
    fi
    reap "$entry" "PR $GITEA_REPO#$n closed, inactive ${PR_MIN_AGE_HOURS}h+, unreferenced"
  else
    if fresh_within "$entry" "$OTHER_MIN_AGE_HOURS"; then
      log "skip $base: modified within ${OTHER_MIN_AGE_HOURS}h (non-PR dir)"
      skipped=$((skipped + 1))
      continue
    fi
    reap "$entry" "non-PR dir inactive ${OTHER_MIN_AGE_HOURS}h+, unreferenced"
  fi
done

log "run done: reaped=$reaped skipped=$skipped bytes=$((reaped_bytes / 1024 / 1024)) MiB (dry-run=$DRY_RUN)"
