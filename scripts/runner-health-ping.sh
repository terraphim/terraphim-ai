#!/usr/bin/env bash
#
# runner-health-ping.sh -- host-side liveness checks for the CI runner fleet
# on the runner host.  Run by a systemd user timer every 15 min.
#
# Replaces the ping-healthchecks and runner-registration steps that were
# removed from .gitea/workflows/runner-health.yml: that workflow occupied a
# scarce queue slot on the shared runner pool every hour, and its external
# checks used sandbox-denied commands (curl, python3, if).  This runs from a
# systemd user timer instead, outside the Actions queue entirely.
#
# Checks, in order:
#   1. External healthchecks.io ping, if RUNNER_HEALTH_PING_URL is set.
#      Skipped with a message when unset -- not a failure.
#   2. Every expected runner unit is active (`systemctl --user is-active`).
#   3. Every Gitea runner process holds an established session *to the Gitea
#      server*.  This is the check that matters: a runner can be registered
#      and idle while never dispatching (the GitHub org-runner failure
#      mode), so "process alive" is not enough -- the established TCP
#      session proves it is registered and polling.  The peer must be the
#      Gitea host, not merely some socket the process happens to hold.  The
#      test is existential: a runner passes when *any* of its established
#      peers is the Gitea host, because a runner may hold several sockets.
#   4. The Gitea org API responds, if GITEA_TOKEN can read it.
#   5. The Gitea online-runner count, if the token has runner-read scope.
#
# Token scope (Refs #3733):
#   The runner's own API token is scoped to the repositories it serves.  It
#   gets HTTP 403 "Must be an organization owner" from every runner-listing
#   endpoint.  A token that cannot read the runner list is reported as
#   "not readable with this token, skipping" -- NOT a failure.  Only a
#   successful response reporting zero online runners is a failure, and a
#   successful response that cannot be parsed is a failure too, because
#   liveness could not be confirmed.  The previous version turned the 403
#   into "0 runners" through a `|| echo '{"runners":[]}'` fallback and
#   reported a live fleet as dead.
#
#   Only an authorisation outcome (HTTP 401/403) is a scope limitation and
#   therefore a skip.  An unreachable Gitea, or a 5xx from it, is a
#   reachability failure and fails the check -- otherwise a Gitea outage
#   would be reported as a token problem and exit 0.
#
# Every network call is bounded by a connect timeout and a total deadline, so
# a blackholed endpoint cannot wedge the oneshot unit and stop the timer
# from running again.
#
# Requires: bash, curl, ss, pgrep, systemctl; getent or python3 to resolve
# the Gitea host; python3 only for the JSON count.
#
# Environment:
#   RUNNER_HEALTH_PING_URL  healthchecks.io (or similar) ping endpoint
#   GITEA_URL               Gitea base URL (default https://git.terraphim.cloud)
#   GITEA_TOKEN             API token (optional; used for checks 4 and 5)
#   GITEA_HOST              Gitea server address (default: derived from GITEA_URL)
#   RUNNER_UNITS            space-separated systemd user units to check
#                           (default: the linux-laptop-gpu runner pool)
#
# Exit status: 0 when every applicable check passed, 1 otherwise.
#
set -uo pipefail

GITEA_URL="${GITEA_URL:-https://git.terraphim.cloud}"
GITEA_HOST="${GITEA_HOST:-$(printf '%s' "$GITEA_URL" | sed -E 's#^https?://([^/:]+).*#\1#')}"
RUNNER_UNITS="${RUNNER_UNITS:-terraphim-gitea-runner.service terraphim-gitea-runner-4.service terraphim-gitea-runner-5.service}"

CURL_CONNECT_TIMEOUT="${CURL_CONNECT_TIMEOUT:-5}"
CURL_MAX_TIME="${CURL_MAX_TIME:-20}"

rc=0

# gitea_peer_addresses -- the GITEA_HOST name plus every address it resolves
# to, as one space-separated line (awk's -v cannot carry a newline).  A runner
# that connects to the Gitea LAN address is therefore accepted without
# weakening the check, and a socket to any other host is not.
gitea_peer_addresses() {
    local resolved=""
    if command -v getent >/dev/null 2>&1; then
        resolved="$(getent ahosts "$GITEA_HOST" 2>/dev/null | awk 'NF { print $1 }' | tr '\n' ' ')"
    elif command -v python3 >/dev/null 2>&1; then
        resolved="$(python3 -c 'import socket,sys
try:
    for info in socket.getaddrinfo(sys.argv[1], None):
        print(info[4][0])
except Exception:
    pass' "$GITEA_HOST" 2>/dev/null | tr '\n' ' ')"
    fi
    printf '%s %s' "$GITEA_HOST" "$resolved"
}

# api_get <url> -- performs the request and sets API_STATUS and API_BODY.
# The status is captured separately from the body, so an authorisation
# refusal (401/403) can be told apart from an unreachable server (000) and
# from a server error (5xx).  A transport failure yields status 000.
api_get() {
    local response
    response="$(curl -s -w '\n%{http_code}' \
        --connect-timeout "$CURL_CONNECT_TIMEOUT" --max-time "$CURL_MAX_TIME" \
        -H "Authorization: token $GITEA_TOKEN" "$1" 2>/dev/null || true)"
    case "$response" in
        *$'\n'*)
            API_STATUS="${response##*$'\n'}"
            API_BODY="${response%$'\n'*}"
            ;;
        *)
            API_STATUS="000"
            API_BODY=""
            ;;
    esac
}

API_STATUS=""
API_BODY=""

# --- 1. External healthchecks.io ping ---
if [ -n "${RUNNER_HEALTH_PING_URL:-}" ]; then
    if curl -fsS --retry 3 --retry-delay 2 \
        --connect-timeout "$CURL_CONNECT_TIMEOUT" --max-time "$CURL_MAX_TIME" \
        "$RUNNER_HEALTH_PING_URL" >/dev/null; then
        echo "ping: OK"
    else
        echo "ping: FAILED"
        rc=1
    fi
else
    echo "ping: RUNNER_HEALTH_PING_URL not set, skipping"
fi

# --- 2. Runner units active ---
for u in $RUNNER_UNITS; do
    state="$(systemctl --user is-active "$u" 2>/dev/null || echo inactive)"
    if [ "$state" = active ]; then
        echo "unit: $u active"
    else
        echo "unit: $u $state"
        rc=1
    fi
done

# --- 3. Established session to the Gitea server ---
# `ss -tnp` rows are "STATE Recv-Q Send-Q Local Peer Process"; the process
# column carries users:(("terraphim-gitea",pid=<pid>,...)).  A row therefore
# belongs to a runner when its pid matches and its state is ESTAB.  The peer
# of every such row is compared with the Gitea host: the runner passes when
# at least one of them is the Gitea server, because a runner may hold
# several sockets at once.  awk is used for the match because this
# repository forbids grep/find for search.
gitea_peers="$(gitea_peer_addresses)"
sessions="$(ss -tnp 2>/dev/null || true)"
found=0
for p in $(pgrep -f 'terraphim-gitea-runner$' 2>/dev/null || true); do
    found=$((found + 1))
    peer="$(printf '%s\n' "$sessions" | awk -v p="$p" -v peers="$gitea_peers" '
        function host_of(s,   n) {
            if (s ~ /^\[/) {
                # Bracketed socket peer: "[addr]:port" -> "addr".
                sub(/^\[/, "", s)
                sub(/\]:.*$/, "", s)
            } else {
                # A bare "host:port" has exactly one colon; a raw IPv6 literal
                # has two or more and carries no port, so it is left alone.
                n = split(s, parts, ":")
                if (n == 2) { sub(/:[0-9]+$/, "", s) }
            }
            return tolower(s)
        }
        BEGIN {
            n = split(peers, want, " ")
            for (i = 1; i <= n; i++) { if (want[i] != "") wl[host_of(want[i])] = 1 }
        }
        $1 == "ESTAB" && index($0, "pid=" p ",") {
            if (host_of($5) in wl) { print $5; exit }
        }')"
    if [ -n "$peer" ]; then
        echo "session: pid $p established to $peer (Gitea host $GITEA_HOST)"
    else
        others="$(printf '%s\n' "$sessions" | awk -v p="$p" '
            $1 == "ESTAB" && index($0, "pid=" p ",") { a[++n] = $5 }
            END {
                s = ""
                for (i = 1; i <= n; i++) { s = s (i > 1 ? ", " : "") a[i] }
                print s
            }')"
        if [ -n "$others" ]; then
            echo "session: pid $p has no established session to the Gitea host $GITEA_HOST (observed peers: $others)"
        else
            echo "session: pid $p has no established session to the Gitea host $GITEA_HOST"
        fi
        rc=1
    fi
done
if [ "$found" -eq 0 ]; then
    echo "session: no terraphim-gitea-runner process found"
    rc=1
fi

# --- 4 and 5. Gitea API reachability and online-runner count ---
if [ -n "${GITEA_TOKEN:-}" ]; then
    api_get "$GITEA_URL/api/v1/orgs/terraphim"
    case "$API_STATUS" in
        2*)
            echo "api: org endpoint reachable"
            ;;
        401|403)
            echo "api: org endpoint not readable with this token, skipping"
            ;;
        000)
            echo "api: Gitea API unreachable"
            rc=1
            ;;
        *)
            echo "api: org endpoint returned HTTP $API_STATUS"
            rc=1
            ;;
    esac

    # The admin-wide runner list, on the route Gitea publishes in its API
    # schema (/admin/actions/runners).  This instance also answers the
    # undeclared alias /admin/runners, but the documented route is used so
    # the contract test mirrors a route that exists in the schema.
    api_get "$GITEA_URL/api/v1/admin/actions/runners"
    case "$API_STATUS" in
        2*)
            if ! command -v python3 >/dev/null 2>&1; then
                echo "runner-count: python3 not available, skipping"
            else
                online="$(printf '%s' "$API_BODY" | python3 -c \
                    'import sys,json
try:
    d=json.load(sys.stdin)
except Exception:
    print("unknown"); raise SystemExit
rs = d.get("runners") if isinstance(d, dict) else d
if not isinstance(rs, list):
    print("unknown"); raise SystemExit
print(sum(1 for r in rs if isinstance(r, dict) and r.get("status")=="online"))')"
                echo "Online runners: $online"
                case "$online" in
                    0)
                        echo "ALERT: no online runners registered"
                        rc=1
                        ;;
                    unknown|"")
                        echo "ALERT: runner list could not be parsed, liveness unconfirmed"
                        rc=1
                        ;;
                esac
            fi
            ;;
        401|403)
            echo "runner-count: token has no runner-read scope, skipping"
            ;;
        000)
            echo "runner-count: Gitea API unreachable"
            rc=1
            ;;
        *)
            echo "runner-count: Gitea API returned HTTP $API_STATUS"
            rc=1
            ;;
    esac
else
    echo "runner-count: GITEA_TOKEN not set, skipping"
fi

exit "$rc"
