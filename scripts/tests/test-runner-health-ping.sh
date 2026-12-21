#!/usr/bin/env bash
# test-runner-health-ping.sh -- contract tests for scripts/runner-health-ping.sh
#
# Locks the host-side liveness contract that replaced the deleted
# .gitea/workflows/runner-health.yml (Refs #3733).
#
# The defect this guards: the script queried the org runner-list endpoint with
# the runner's own repo-scoped token, got HTTP 403 "Must be an organization
# owner", and its `|| echo '{"runners":[]}'` fallback turned that into "0
# runners" -- so a live fleet was reported as dead on every run.  The contract
# is therefore:
#
#   * a token that cannot read the runner list is reported and SKIPPED; it is
#     never turned into a zero count and never a failure
#   * only a successful response reporting zero online runners fails
#   * only an authorisation outcome (401/403) is a scope skip; an unreachable
#     Gitea (000) or a server error (5xx) is a reachability failure
#   * the external ping is skipped, not failed, when RUNNER_HEALTH_PING_URL
#     is unset
#   * every expected runner unit must be active
#   * every runner process must hold an established session *to the Gitea
#     host* -- "process alive" alone does not prove it can dispatch, and a
#     socket to some other host does not either
#
# Hermetic: no systemd, no Gitea, no network.  systemctl, ss, pgrep and curl
# are stubbed through PATH; python3 is the real interpreter, so the runner
# count is genuinely parsed rather than asserted against a canned string.

set -uo pipefail

THIS_DIR="$(cd "$(dirname "$0")" && pwd)"
PING_SH="${THIS_DIR}/../runner-health-ping.sh"

[ -f "$PING_SH" ] || { echo "FAIL: missing $PING_SH" >&2; exit 1; }

TMP="$(mktemp -d)"
trap '/bin/rm -rf "$TMP"' EXIT

BIN="${TMP}/bin"
mkdir -p "$BIN"

# The Gitea host used by every case.  203.0.113.10 is an RFC 5737
# documentation address, so it never resolves anywhere and the peer
# comparison is deterministic.
GITEA_HOST_ADDR="203.0.113.10"

# --- injected curl ------------------------------------------------------------
# The script asks for the status separately from the body, the way
# `curl -s -w '\n%{http_code}'` does, so the stub answers with the body, a
# newline and the status.  A transport failure answers "\n000" and exits 7,
# exactly as curl does.  Every invocation is recorded so the contract can
# assert that the network calls are bounded.
cat > "${BIN}/curl" <<'EOF'
#!/usr/bin/env bash
url=""
for a in "$@"; do
    case "$a" in
        http://*|https://*) url="$a" ;;
    esac
done

if [ -n "${STUB_CURL_ARGV_FILE:-}" ]; then
    printf '%s\n' "$*" >> "$STUB_CURL_ARGV_FILE"
fi

reply() {  # reply <status> <body>
    printf '%s\n%s' "$2" "$1"
}

case "$url" in
    */api/v1/orgs/terraphim)
        if [ "${STUB_ORG_TRANSPORT_ERROR:-0}" = "1" ]; then
            printf '\n000'
            exit 7
        fi
        st="${STUB_ORG_STATUS:-200}"
        if [ "$st" = "200" ]; then
            reply 200 '{"id":1,"username":"terraphim"}'
        else
            reply "$st" '{"message":"forbidden"}'
        fi
        exit 0
        ;;
    */api/v1/admin/actions/runners)
        if [ "${STUB_RUNNERS_TRANSPORT_ERROR:-0}" = "1" ]; then
            printf '\n000'
            exit 7
        fi
        st="${STUB_RUNNERS_STATUS:-200}"
        body="${STUB_RUNNERS_BODY:-}"
        if [ -z "$body" ]; then
            body='{"runners":[{"id":1,"status":"online"},{"id":2,"status":"online"}]}'
        fi
        if [ "$st" = "200" ]; then
            reply 200 "$body"
        else
            reply "$st" '{"message":"forbidden"}'
        fi
        exit 0
        ;;
esac

# The external healthchecks.io ping, fetched with `curl -f`.  It is matched
# by exact URL: any other unrecognised URL is a transport error, so a script
# that asks for a route this stub does not serve fails loudly instead of
# being answered as if it were the ping.
if [ "$url" = "${STUB_PING_URL:-https://hc.invalid/ping-abc}" ]; then
    if [ "${STUB_PING_TRANSPORT_ERROR:-0}" = "1" ]; then
        exit 7
    fi
    [ "${STUB_PING_STATUS:-200}" = "200" ] || exit 22
    exit 0
fi

printf 'unexpected url: %s\n' "$url" >&2
exit 7
EOF
chmod +x "${BIN}/curl"

# --- injected systemctl -------------------------------------------------------
# `systemctl --user is-active <unit>`: active unless the unit is named by
# STUB_INACTIVE_UNIT.
cat > "${BIN}/systemctl" <<'EOF'
#!/usr/bin/env bash
unit=""
for a in "$@"; do
    case "$a" in *.service) unit="$a" ;; esac
done
if [ -n "$unit" ] && [ "$unit" = "${STUB_INACTIVE_UNIT:-}" ]; then
    echo "inactive"
    exit 3
fi
echo "active"
exit 0
EOF
chmod +x "${BIN}/systemctl"

# --- injected pgrep -----------------------------------------------------------
# `pgrep -f 'terraphim-gitea-runner$'`: one pid per line.
cat > "${BIN}/pgrep" <<'EOF'
#!/usr/bin/env bash
for p in ${STUB_RUNNER_PIDS-4242 4243}; do
    printf '%s\n' "$p"
done
exit 0
EOF
chmod +x "${BIN}/pgrep"

# --- injected ss --------------------------------------------------------------
# `ss -tnp` rows: STATE Recv-Q Send-Q Local Peer Process.  The peer defaults
# to the Gitea host the script was told about.  STUB_EXTRA_PEER adds a second
# socket for the first pid, listed BEFORE the Gitea one, so the contract can
# pin the existential "any established peer to Gitea" behaviour.
cat > "${BIN}/ss" <<'EOF'
#!/usr/bin/env bash
printf 'State Recv-Q Send-Q Local Address:Port Peer Address:Port Process\n'
first=1
for p in ${STUB_RUNNER_PIDS-4242 4243}; do
    if [ "$first" = "1" ] && [ -n "${STUB_EXTRA_PEER:-}" ]; then
        printf '%s 0 0 10.0.0.5:%s %s users:(("terraphim-gitea",pid=%s,fd=8))\n' \
            "${STUB_SESSION_STATE:-ESTAB}" "$((30000 + p))" "$STUB_EXTRA_PEER" "$p"
    fi
    printf '%s 0 0 10.0.0.5:%s %s users:(("terraphim-gitea",pid=%s,fd=7))\n' \
        "${STUB_SESSION_STATE:-ESTAB}" "$((20000 + p))" "${STUB_PEER:-203.0.113.10:443}" "$p"
    first=0
done
exit 0
EOF
chmod +x "${BIN}/ss"

PASS=0
FAILURES=0
CASE=""
OUT=""
rc=0

ARGV_FILE="${TMP}/curl.argv"

fail() { echo "FAIL [${CASE}]: $*" >&2; FAILURES=$((FAILURES + 1)); }
pass() { PASS=$((PASS + 1)); }

# run_ping [VAR=value ...] -- runs the script with the stub PATH.  The two
# optional inputs are unset first so a case never inherits the previous one.
run_ping() {
    rm -f "$ARGV_FILE"
    OUT="$(env -u RUNNER_HEALTH_PING_URL -u GITEA_TOKEN -u GITEA_HOST \
        "PATH=${BIN}:${PATH}" \
        GITEA_URL="https://gitea.invalid" \
        GITEA_HOST="$GITEA_HOST_ADDR" \
        RUNNER_UNITS="test-runner-a.service test-runner-b.service" \
        STUB_CURL_ARGV_FILE="$ARGV_FILE" \
        "$@" bash "$PING_SH" 2>&1)"
    rc=$?
}

contains() {
    case "$OUT" in
        *"$1"*) return 0 ;;
        *) return 1 ;;
    esac
}

# --- case 1: an unset ping URL is skipped, not failed -------------------------
CASE="ping-url-unset-is-skipped"
run_ping
[ "$rc" -eq 0 ] || fail "an unset RUNNER_HEALTH_PING_URL must not fail the check; got $rc; output: $OUT"
contains "ping: RUNNER_HEALTH_PING_URL not set, skipping" \
    || fail "the unset ping URL must be reported as skipped; got: $OUT"
pass

# --- case 2: a reachable ping URL passes --------------------------------------
CASE="ping-url-ok"
run_ping RUNNER_HEALTH_PING_URL="https://hc.invalid/ping-abc"
[ "$rc" -eq 0 ] || fail "a reachable ping URL must not fail the check; got $rc; output: $OUT"
contains "ping: OK" || fail "expected 'ping: OK'; got: $OUT"
pass

# --- case 3: an unreachable ping URL fails ------------------------------------
CASE="ping-url-failed"
run_ping RUNNER_HEALTH_PING_URL="https://hc.invalid/ping-abc" STUB_PING_STATUS="403"
[ "$rc" -ne 0 ] || fail "an unreachable ping URL must fail the check; output: $OUT"
contains "ping: FAILED" || fail "expected 'ping: FAILED'; got: $OUT"
pass

# --- case 4: every expected unit must be active ------------------------------
CASE="all-units-active"
run_ping
contains "unit: test-runner-a.service active" || fail "expected unit a to be active; got: $OUT"
contains "unit: test-runner-b.service active" || fail "expected unit b to be active; got: $OUT"
pass

# --- case 5: an inactive unit fails ------------------------------------------
CASE="inactive-unit-fails"
run_ping STUB_INACTIVE_UNIT="test-runner-b.service"
[ "$rc" -ne 0 ] || fail "an inactive runner unit must fail the check; output: $OUT"
contains "unit: test-runner-b.service inactive" \
    || fail "the inactive unit must be reported by name; got: $OUT"
pass

# --- case 6: an established session to the Gitea host passes ------------------
CASE="established-session-passes"
run_ping
contains "session: pid 4242 established to $GITEA_HOST_ADDR:443" \
    || fail "a runner with an established session to the Gitea host must be reported; got: $OUT"
[ "$rc" -eq 0 ] || fail "an established session must not fail the check; got $rc; output: $OUT"
pass

# --- case 7: a session that is not established fails --------------------------
CASE="no-established-session-fails"
run_ping STUB_SESSION_STATE="CLOSE-WAIT"
[ "$rc" -ne 0 ] || fail "a runner without an established session must fail the check; output: $OUT"
contains "has no established session" \
    || fail "the missing session must be reported; got: $OUT"
pass

# --- case 8: no runner process at all fails -----------------------------------
CASE="no-runner-process-fails"
run_ping STUB_RUNNER_PIDS=""
[ "$rc" -ne 0 ] || fail "a host with no runner process must fail the check; output: $OUT"
contains "no terraphim-gitea-runner process found" \
    || fail "the missing runner process must be reported; got: $OUT"
pass

# --- case 9: an established session to an unrelated host fails ----------------
# The runner process may hold other sockets.  Only a session to the Gitea host
# proves it is registered and polling.
CASE="established-session-to-wrong-host-fails"
run_ping STUB_PEER="198.51.100.7:443"
[ "$rc" -ne 0 ] || fail "an established session to an unrelated host must fail the check; output: $OUT"
contains "has no established session to the Gitea host $GITEA_HOST_ADDR" \
    || fail "the missing Gitea session must be reported; got: $OUT"
contains "observed peers: 198.51.100.7:443" \
    || fail "the observed peer must be reported; got: $OUT"
pass

# --- case 10: a Gitea socket among several sockets still passes --------------
# The check is existential: the runner may hold several established sockets,
# and it passes when any one of them is the Gitea host.  The unrelated socket
# is listed first, so a "first match wins" implementation would fail here.
CASE="gitea-socket-among-many-passes"
run_ping STUB_EXTRA_PEER="198.51.100.7:443"
[ "$rc" -eq 0 ] || fail "a Gitea session must pass even when an unrelated socket is listed first; got $rc; output: $OUT"
contains "session: pid 4242 established to $GITEA_HOST_ADDR:443" \
    || fail "the Gitea peer must be reported; got: $OUT"
pass

# --- case 11: every network call is bounded ----------------------------------
# The unit is a oneshot with no TimeoutStartSec, so an unbounded curl could
# wedge the timer and stop the check from ever running again.
CASE="network-calls-are-bounded"
run_ping GITEA_TOKEN="org-owner-token" RUNNER_HEALTH_PING_URL="https://hc.invalid/ping-abc"
if [ ! -s "$ARGV_FILE" ]; then
    fail "the curl stub recorded no invocations"
else
    unbounded="$(awk '{
        has_connect = (index($0, "--connect-timeout") > 0)
        has_max = (index($0, "--max-time") > 0)
        if (!has_connect || !has_max) { print NR }
    }' "$ARGV_FILE")"
    [ -z "$unbounded" ] \
        || fail "every curl call must carry a connect timeout and a total deadline; unbounded calls: $unbounded"
fi
pass

# --- case 12: a token without runner-read scope is skipped, not failed --------
# This is the regression case for the reported defect: the runner's own
# repo-scoped token gets HTTP 403 from the runner-list endpoint.
CASE="token-without-runner-read-scope-is-skipped"
run_ping GITEA_TOKEN="repo-scoped-token" STUB_RUNNERS_STATUS="403"
[ "$rc" -eq 0 ] || fail "a token that cannot read the runner list must not fail the check; got $rc; output: $OUT"
contains "runner-count: token has no runner-read scope, skipping" \
    || fail "the scope limitation must be reported; got: $OUT"
contains "ALERT: no online runners registered" \
    && fail "a 403 must never be reported as zero online runners; got: $OUT"
pass

# --- case 13: a readable org endpoint is reported ----------------------------
CASE="org-endpoint-reachable"
run_ping GITEA_TOKEN="org-owner-token"
contains "api: org endpoint reachable" || fail "expected the org endpoint to be reported reachable; got: $OUT"
pass

# --- case 14: an unreadable org endpoint is skipped, not failed ---------------
CASE="org-endpoint-not-readable-is-skipped"
run_ping GITEA_TOKEN="repo-scoped-token" STUB_ORG_STATUS="403"
[ "$rc" -eq 0 ] || fail "an unreadable org endpoint must not fail the check; got $rc; output: $OUT"
contains "api: org endpoint not readable with this token, skipping" \
    || fail "the scope limitation must be reported; got: $OUT"
pass

# --- case 15: zero online runners in a successful response fails --------------
CASE="zero-online-runners-fails"
run_ping GITEA_TOKEN="org-owner-token" STUB_RUNNERS_BODY='{"runners":[]}'
[ "$rc" -ne 0 ] || fail "a successful response reporting zero online runners must fail; output: $OUT"
contains "Online runners: 0" || fail "expected the count to be reported as 0; got: $OUT"
contains "ALERT: no online runners registered" \
    || fail "the zero-runner alert must be raised; got: $OUT"
pass

# --- case 16: online runners in a successful response pass --------------------
CASE="online-runners-pass"
run_ping GITEA_TOKEN="org-owner-token" \
    STUB_RUNNERS_BODY='{"runners":[{"id":1,"status":"online"},{"id":2,"status":"offline"}]}'
[ "$rc" -eq 0 ] || fail "a fleet with online runners must pass; got $rc; output: $OUT"
contains "Online runners: 1" || fail "expected exactly 1 online runner; got: $OUT"
pass

# --- case 17: a bare-array runner list is counted too -------------------------
# Older Gitea builds answer the runner-list endpoint with a bare array; the
# count must not silently collapse to zero there.
CASE="bare-array-runner-list-counted"
run_ping GITEA_TOKEN="org-owner-token" \
    STUB_RUNNERS_BODY='[{"id":1,"status":"online"},{"id":2,"status":"online"}]'
[ "$rc" -eq 0 ] || fail "a bare-array runner list must be counted; got $rc; output: $OUT"
contains "Online runners: 2" || fail "expected 2 online runners from the array form; got: $OUT"
pass

# --- case 18: an unparseable runner list fails --------------------------------
# Liveness could not be confirmed, so this must not pass silently.
CASE="unparseable-runner-list-fails"
run_ping GITEA_TOKEN="org-owner-token" STUB_RUNNERS_BODY="not-json"
[ "$rc" -ne 0 ] || fail "an unparseable runner list must fail the check; output: $OUT"
contains "ALERT: runner list could not be parsed" \
    || fail "the parse failure must be reported; got: $OUT"
pass

# --- case 19: no token at all is skipped, not failed --------------------------
CASE="no-token-is-skipped"
run_ping
[ "$rc" -eq 0 ] || fail "an absent GITEA_TOKEN must not fail the check; got $rc; output: $OUT"
contains "runner-count: GITEA_TOKEN not set, skipping" \
    || fail "the absent token must be reported; got: $OUT"
pass

# --- case 20: a Gitea server error is a reachability failure, not a skip ------
# Only 401/403 is an authorisation outcome.  A 5xx must fail.
CASE="runners-endpoint-server-error-fails"
run_ping GITEA_TOKEN="org-owner-token" STUB_RUNNERS_STATUS="500"
[ "$rc" -ne 0 ] || fail "a 500 from the runner list must fail the check; output: $OUT"
contains "runner-count: Gitea API returned HTTP 500" \
    || fail "the server error must be reported as such; got: $OUT"
contains "no runner-read scope" \
    && fail "a server error must not be reported as a token-scope limitation; got: $OUT"
pass

# --- case 21: an unreachable Gitea is a reachability failure, not a skip ------
CASE="runners-endpoint-unreachable-fails"
run_ping GITEA_TOKEN="org-owner-token" STUB_RUNNERS_TRANSPORT_ERROR="1"
[ "$rc" -ne 0 ] || fail "an unreachable Gitea must fail the check; output: $OUT"
contains "runner-count: Gitea API unreachable" \
    || fail "the transport failure must be reported as such; got: $OUT"
contains "no runner-read scope" \
    && fail "a transport failure must not be reported as a token-scope limitation; got: $OUT"
pass

# --- case 22: an org-endpoint server error fails -----------------------------
CASE="org-endpoint-server-error-fails"
run_ping GITEA_TOKEN="org-owner-token" STUB_ORG_STATUS="500"
[ "$rc" -ne 0 ] || fail "a 500 from the org endpoint must fail the check; output: $OUT"
contains "api: org endpoint returned HTTP 500" \
    || fail "the server error must be reported as such; got: $OUT"
pass

# --- case 23: an unreachable org endpoint fails -------------------------------
CASE="org-endpoint-unreachable-fails"
run_ping GITEA_TOKEN="org-owner-token" STUB_ORG_TRANSPORT_ERROR="1"
[ "$rc" -ne 0 ] || fail "an unreachable Gitea must fail the org check; output: $OUT"
contains "api: Gitea API unreachable" \
    || fail "the transport failure must be reported as such; got: $OUT"
pass

# --- case 24: the script documents the environment contract -------------------
CASE="environment-contract-is-documented"
SCRIPT_TEXT="$(cat "$PING_SH")"
for var in RUNNER_HEALTH_PING_URL GITEA_URL GITEA_TOKEN GITEA_HOST RUNNER_UNITS; do
    case "$SCRIPT_TEXT" in
        *"$var"*) ;;
        *) fail "the header must document ${var}" ;;
    esac
done
pass

# --- case 25: the failure-masking fallback is gone ----------------------------
# The old script turned a 403 into a zero count here; the pattern must not
# come back.  Whole-line comments are dropped first: the header names the
# removed pattern on purpose, and the contract is about the executable body.
CASE="no-failure-masking-fallback"
CODE_TEXT="$(printf '%s\n' "$SCRIPT_TEXT" | awk '{
    line = $0
    sub(/^[ \t]+/, "", line)
    if (line ~ /^#/) next
    print
}')"
case "$CODE_TEXT" in
    *'{"runners":[]}'*)
        fail "the script must not substitute an empty runner list for a failed API call"
        ;;
esac
pass

# --- case 26: the systemd unit bounds the run ---------------------------------
# The script's own deadlines are the primary bound; the unit's TimeoutStartSec
# is the backstop that stops a wedged oneshot from keeping the timer from
# firing again.
CASE="systemd-unit-bounds-the-run"
UNIT_SH="${THIS_DIR}/../systemd/runner-health-ping.service"
if [ ! -f "$UNIT_SH" ]; then
    fail "missing $UNIT_SH"
elif ! awk '/^[[:space:]]*TimeoutStartSec=/ { found = 1 } END { exit !found }' "$UNIT_SH"; then
    fail "the oneshot unit must declare TimeoutStartSec so a wedged run cannot stop the timer"
fi
pass

# --- case 27: the API routes are the documented ones --------------------------
# The stub must mirror a route that exists in Gitea's published API schema,
# not an undeclared alias, so that agreement between the script and the stub
# is also agreement with the server.
CASE="api-routes-are-the-documented-ones"
run_ping GITEA_TOKEN="org-owner-token" RUNNER_HEALTH_PING_URL="https://hc.invalid/ping-abc"
routes="$(awk '{ for (i = 1; i <= NF; i++) if ($i ~ /^https?:\/\//) print $i }' "$ARGV_FILE" | sort -u)"
for expected in \
    "https://gitea.invalid/api/v1/orgs/terraphim" \
    "https://gitea.invalid/api/v1/admin/actions/runners"
do
    if ! printf '%s\n' "$routes" | awk -v r="$expected" '$0 == r { found = 1 } END { exit !found }'; then
        fail "the script must request ${expected}; requested: $(printf '%s' "$routes" | tr '\n' ' ')"
    fi
done
pass

# --- case 28: an IPv6 peer matches the Gitea host ----------------------------
# A raw resolved IPv6 address is unbracketed, while the socket peer is
# bracketed.  Stripping a port from the raw address would mangle it and
# report a healthy IPv6 runner as disconnected.
CASE="ipv6-peer-matches-the-gitea-host"
run_ping GITEA_HOST="2001:db8::10" STUB_PEER="[2001:db8::10]:443"
[ "$rc" -eq 0 ] || fail "an IPv6 Gitea session must pass; got $rc; output: $OUT"
contains "session: pid 4242 established to [2001:db8::10]:443" \
    || fail "the IPv6 peer must be reported; got: $OUT"
pass

if [ "$FAILURES" -eq 0 ]; then
    echo "PASS: runner health ping contract (${PASS} assertions)"
    exit 0
fi
echo "FAILURES: $FAILURES" >&2
exit 1
