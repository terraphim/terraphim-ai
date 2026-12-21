# scripts/ci/ -- CI and Infrastructure Health Scripts

Host: bigbox (terraphim-ai development server)

## runner-health-check.sh

Checks Gitea act-runner health via API and process detection.

```bash
# One-off check
./scripts/ci/runner-health-check.sh

# With custom stale threshold
./scripts/ci/runner-health-check.sh --stale-minutes 15

# Cron (every 10 minutes)
*/10 * * * * /home/alex/projects/terraphim/terraphim-ai/scripts/ci/runner-health-check.sh
```

## runner-service-drop-in.conf

Systemd restart policy for act-runner. Apply with:

```bash
sudo mkdir -p /etc/systemd/system/act-runner.service.d/
sudo cp scripts/ci/runner-service-drop-in.conf /etc/systemd/system/act-runner.service.d/restart.conf
sudo systemctl daemon-reload
sudo systemctl restart act-runner
```

## memory-alert.sh

Memory usage alerting for adf-orchestrator and other services.

```bash
# Check adf-orchestrator at 80% threshold
./scripts/ci/memory-alert.sh --service adf-orchestrator --threshold 80

# Cron (every 5 minutes)
*/5 * * * * /home/alex/projects/terraphim/terraphim-ai/scripts/ci/memory-alert.sh --service adf-orchestrator --threshold 80
```

## ci-target-reaper.sh

Retention reaper for per-PR/per-agent CI build dirs in `/var/tmp/alex-i3670` on
linux-laptop-gpu (Refs #3736). These dirs (`ci-prNNNN-target`, `ci-<tag>-target`,
agent probe dirs) are created by ad-hoc validation builds outside the systemd
runners and previously never got cleaned up, reaching 171+ GiB.

Policy:

- `ci-prNNNN-*`: reaped only when PR NNNN in `terraphim/terraphim-ai` is closed
  (merged or not) AND the tree is inactive for 24h+ AND unreferenced by any process.
- everything else: reaped only when inactive for 72h+ AND unreferenced.
- anything in doubt (open PR, API failure, recent modification, process reference,
  non-directory): skipped with a logged reason.

Install on the host:

```bash
install -m755 scripts/ci/ci-target-reaper.sh ~/.local/bin/ci-target-reaper
install -m644 scripts/ci/systemd/ci-target-reaper.{service,timer} ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now ci-target-reaper.timer
```

Manual run: `ci-target-reaper --dry-run` (or without the flag for a live run).
Log: `~/.local/state/ci-target-reaper.log`.
