# Managed remote CLI

Build `terraphim_rlm` with `--features managed-remote`. This feature includes the
CLI feature. Managed jobs are a separate, fixed-route API; they are not an RLM
execution backend and never fall back to `bash`, Local, Docker, Apple Container,
Firecracker, E2B, another host, or another SSH command.

The complete client surface is:

```text
terraphim_rlm managed --config <absolute-client-config> identity
terraphim_rlm managed --config <absolute-client-config> submit \
  --source-archive <source.tar> < submit-request.json
terraphim_rlm managed --config <absolute-client-config> status < run-request.json
terraphim_rlm managed --config <absolute-client-config> cancel < run-request.json
terraphim_rlm managed --config <absolute-client-config> collect \
  --output <collection.tar> < run-request.json
```

`identity` takes no stdin. `submit` reads exactly one
`terraphim.rlm.managed-job/1` `SubmitRequest` JSON object from stdin; the source
tar's length and digest must match its binding. `status`, `cancel`, and `collect`
read one `RunRequest` JSON object. Cancellation requires a nonce. `collect`
verifies the remote archive frame and binding before writing `--output` and
returns its path and SHA-256. Collection is idempotent: if a response is lost or
fails local verification, `collect` may be repeated to a new `--output`, and the
endpoint re-verifies the anchored evidence and re-serves the same deterministic
archive. The client never retries on its own.

If a worker leader exits while processes remain in its owned process group, the
run is never reported as completed. After a short natural-drain wait the
supervisor records `descendants_survived` (accepted, not completed, not
delivered, outcome unknown), which status reports. The supervisor stays alive,
sends TERM to the group, waits `cancellation_grace_ms`, then sends KILL if
needed. Once the group is proved empty the run becomes `cancelled`, with
anchored cancellation evidence that is collected like any other cancelled run.
If the group is still not empty after KILL, the run stays `descendants_survived`.
The diagnostic records the process group and the signals sent
(`descendants_survived;pgid=<pgid>;supervisor_cleanup_signals=TERM[,KILL]`); it
is not part of the anchored completion object.

All commands emit the normal `CliResponse` JSON envelope. No command accepts a
host, user, port, SSH option, remote path, executable, argv, or shell command.
Those values come only from the protected config. The endpoint binary has a
separate operator-only surface:

```text
terraphim_rlm_remote --config <absolute-worker-config> \
  identity|submit|status|cancel|collect
```

`supervise <run-id>` exists only for endpoint-internal detached ownership and is
not a managed-client operation.
