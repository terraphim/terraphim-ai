#!/bin/bash
# Behavioral tests for fail-closed checksum verification, atomic binary
# installation, and fail-closed/cargo-backed source fallback in
# scripts/security-verification.sh and scripts/install.sh (Refs #3773).

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_SCRIPTS_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
INSTALL_SH="${REPO_SCRIPTS_DIR}/install.sh"
VERIFY_SH="${REPO_SCRIPTS_DIR}/security-verification.sh"

TMP_ROOT="$(mktemp -d)"
SERVER_PID=""

cleanup() {
    if [[ -n "$SERVER_PID" ]]; then
        kill "$SERVER_PID" 2>/dev/null || true
        wait "$SERVER_PID" 2>/dev/null || true
    fi
    rm -rf "$TMP_ROOT"
}
trap cleanup EXIT

compute_sha256() {
    local file_path=$1
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$file_path" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$file_path" | awk '{print $1}'
    else
        echo "ERROR: neither sha256sum nor shasum found" >&2
        exit 1
    fi
}

FAILURES=0

assert_eq() {
    local actual=$1
    local expected=$2
    local msg=$3
    if [[ "$actual" != "$expected" ]]; then
        echo "FAIL: $msg (expected '$expected', got '$actual')" >&2
        FAILURES=$((FAILURES + 1))
    fi
}

assert_file_content() {
    local file_path=$1
    local expected=$2
    local msg=$3
    if [[ ! -f "$file_path" ]]; then
        echo "FAIL: $msg (file missing: $file_path)" >&2
        FAILURES=$((FAILURES + 1))
        return
    fi
    local actual
    actual="$(cat "$file_path")"
    assert_eq "$actual" "$expected" "$msg"
}

assert_no_temp_files() {
    local dir=$1
    local msg=$2
    local leftovers
    leftovers="$(find "$dir" -maxdepth 1 -name '.*' -not -name '.' -not -name '..' | wc -l | tr -d ' ')"
    assert_eq "$leftovers" "0" "$msg"
}

# Start a local Python HTTP server on 127.0.0.1 with an ephemeral port
WEB_ROOT="${TMP_ROOT}/www"
mkdir -p "${WEB_ROOT}/v1.0.0" "${WEB_ROOT}/v1.1.0" "${WEB_ROOT}/v1.2.0" "${WEB_ROOT}/v1.3.0"
PORT_FILE="${TMP_ROOT}/server.port"

python3 - "${WEB_ROOT}" "${PORT_FILE}" << 'PYEOF' &
import functools
import http.server
import os
import sys

root_dir = sys.argv[1]
port_file = sys.argv[2]

class QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, format, *args):
        pass

handler = functools.partial(QuietHandler, directory=root_dir)
httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
port = httpd.server_address[1]
with open(port_file, "w") as f:
    f.write(str(port))
httpd.serve_forever()
PYEOF
SERVER_PID=$!

# Wait up to ~5s (50 * 0.1s) for server port file without GNU timeout
for _ in $(seq 1 50); do
    if [[ -s "$PORT_FILE" ]]; then
        break
    fi
    sleep 0.1
done

if [[ ! -s "$PORT_FILE" ]]; then
    echo "ERROR: local test HTTP server failed to start" >&2
    exit 1
fi

PORT="$(cat "$PORT_FILE")"
BASE_URL="http://127.0.0.1:${PORT}"

# Prepare test payloads and checksums
SAMPLE_BIN="${TMP_ROOT}/sample-my-tool"
printf '#!/bin/sh\necho "NEW_VERIFIED_BINARY"\n' > "$SAMPLE_BIN"
SAMPLE_HASH="$(compute_sha256 "$SAMPLE_BIN")"

# v1.0.0: valid asset + valid checksums.txt
cp "$SAMPLE_BIN" "${WEB_ROOT}/v1.0.0/my-tool"
printf '%s  my-tool\n' "$SAMPLE_HASH" > "${WEB_ROOT}/v1.0.0/checksums.txt"

# v1.1.0: valid asset, NO checksums.txt
printf '#!/bin/sh\necho "NO_CHECKSUMS_BINARY"\n' > "${WEB_ROOT}/v1.1.0/my-tool-nocheck"

# v1.2.0: valid asset, checksums.txt lacks entry for my-tool-missing-entry
printf '#!/bin/sh\necho "MISSING_ENTRY_BINARY"\n' > "${WEB_ROOT}/v1.2.0/my-tool-missing-entry"
printf '%s  some-other-tool\n' "$SAMPLE_HASH" > "${WEB_ROOT}/v1.2.0/checksums.txt"

# v1.3.0: valid asset, checksums.txt has WRONG checksum for my-tool-badhash
printf '#!/bin/sh\necho "TAMPERED_BINARY"\n' > "${WEB_ROOT}/v1.3.0/my-tool-badhash"
printf '0000000000000000000000000000000000000000000000000000000000000000  my-tool-badhash\n' > "${WEB_ROOT}/v1.3.0/checksums.txt"

# Run a bash subshell that sources security-verification.sh (and install.sh)
run_with_scripts() {
    local code=$1
    bash -c "
        set -euo pipefail
        export GITHUB_RELEASES='${BASE_URL}'
        source '${INSTALL_SH}'
        source '${VERIFY_SH}'
        ${code}
    " >/dev/null 2>&1
}

# Run a bash subshell WITHOUT set -e sourcing only security-verification.sh
run_verify_no_errexit() {
    local code=$1
    bash -c "
        export GITHUB_RELEASES='${BASE_URL}'
        source '${VERIFY_SH}'
        ${code}
    " >/dev/null 2>&1
}

echo "Running installer security and atomicity behavioral tests..."

# Test 1: verify_binary_with_checksums fails closed when checksums.txt cannot be downloaded (even without set -e)
if run_verify_no_errexit "SKIP_VERIFY=false; verify_binary_with_checksums '${SAMPLE_BIN}' 'my-tool-nocheck' 'v1.1.0'"; then
    echo "FAIL: Test 1 - verify_binary_with_checksums should fail when checksums.txt is 404" >&2
    FAILURES=$((FAILURES + 1))
else
    echo "PASS: Test 1 - verify_binary_with_checksums fails closed on missing checksums.txt"
fi

# Test 2: verify_binary_with_checksums fails closed when asset entry is missing from checksums.txt (even without set -e)
if run_verify_no_errexit "SKIP_VERIFY=false; verify_binary_with_checksums '${WEB_ROOT}/v1.2.0/my-tool-missing-entry' 'my-tool-missing-entry' 'v1.2.0'"; then
    echo "FAIL: Test 2 - verify_binary_with_checksums should fail when asset entry is missing" >&2
    FAILURES=$((FAILURES + 1))
else
    echo "PASS: Test 2 - verify_binary_with_checksums fails closed on missing asset entry"
fi

# Test 3: verify_binary_with_checksums fails closed on checksum mismatch (even without set -e)
if run_verify_no_errexit "SKIP_VERIFY=false; verify_binary_with_checksums '${WEB_ROOT}/v1.3.0/my-tool-badhash' 'my-tool-badhash' 'v1.3.0'"; then
    echo "FAIL: Test 3 - verify_binary_with_checksums should fail on checksum mismatch" >&2
    FAILURES=$((FAILURES + 1))
else
    echo "PASS: Test 3 - verify_binary_with_checksums fails closed on checksum mismatch"
fi

# Test 3b: verify_checksum fails closed on empty expected checksum
if run_verify_no_errexit "SKIP_VERIFY=false; verify_checksum '${SAMPLE_BIN}' ''"; then
    echo "FAIL: Test 3b - verify_checksum should fail closed on empty expected checksum" >&2
    FAILURES=$((FAILURES + 1))
else
    echo "PASS: Test 3b - verify_checksum fails closed on empty expected checksum"
fi

# Test 4: verify_binary_with_checksums succeeds when checksums.txt matches
if run_with_scripts "SKIP_VERIFY=false verify_binary_with_checksums '${SAMPLE_BIN}' 'my-tool' 'v1.0.0'"; then
    echo "PASS: Test 4 - verify_binary_with_checksums succeeds on valid checksum"
else
    echo "FAIL: Test 4 - verify_binary_with_checksums should succeed on valid checksum" >&2
    FAILURES=$((FAILURES + 1))
fi

# Test 5: verify_binary_with_checksums skips verification when SKIP_VERIFY=true
if run_with_scripts "SKIP_VERIFY=true verify_binary_with_checksums '${SAMPLE_BIN}' 'my-tool-nocheck' 'v1.1.0'"; then
    echo "PASS: Test 5 - verify_binary_with_checksums allows SKIP_VERIFY=true"
else
    echo "FAIL: Test 5 - verify_binary_with_checksums should succeed when SKIP_VERIFY=true" >&2
    FAILURES=$((FAILURES + 1))
fi

# Test 6: install_binary fails on HTTP 404 and preserves existing target binary
INSTALL_DIR_6="${TMP_ROOT}/install-6"
mkdir -p "$INSTALL_DIR_6"
printf 'OLD_GOOD_BINARY\n' > "${INSTALL_DIR_6}/missing-tool"
chmod 0755 "${INSTALL_DIR_6}/missing-tool"
if run_with_scripts "INSTALL_DIR='${INSTALL_DIR_6}' SKIP_VERIFY=false install_binary 'missing-tool' '${BASE_URL}/v1.0.0/missing-tool' 'v1.0.0'"; then
    echo "FAIL: Test 6 - install_binary should fail on HTTP 404" >&2
    FAILURES=$((FAILURES + 1))
else
    echo "PASS: Test 6a - install_binary returns non-zero on HTTP 404"
fi
assert_file_content "${INSTALL_DIR_6}/missing-tool" "OLD_GOOD_BINARY" "Test 6b - existing binary preserved on 404"
assert_no_temp_files "$INSTALL_DIR_6" "Test 6c - no temp files left behind on 404"

# Test 7: install_binary fails on bad checksum and preserves existing target binary
INSTALL_DIR_7="${TMP_ROOT}/install-7"
mkdir -p "$INSTALL_DIR_7"
printf 'OLD_GOOD_BINARY\n' > "${INSTALL_DIR_7}/my-tool-badhash"
chmod 0755 "${INSTALL_DIR_7}/my-tool-badhash"
if run_with_scripts "INSTALL_DIR='${INSTALL_DIR_7}' SKIP_VERIFY=false install_binary 'my-tool-badhash' '${BASE_URL}/v1.3.0/my-tool-badhash' 'v1.3.0'"; then
    echo "FAIL: Test 7 - install_binary should fail on checksum mismatch" >&2
    FAILURES=$((FAILURES + 1))
else
    echo "PASS: Test 7a - install_binary returns non-zero on checksum mismatch"
fi
assert_file_content "${INSTALL_DIR_7}/my-tool-badhash" "OLD_GOOD_BINARY" "Test 7b - existing binary preserved on checksum mismatch"
assert_no_temp_files "$INSTALL_DIR_7" "Test 7c - no temp files left behind on checksum mismatch"

# Test 8: install_binary fails when checksums.txt is missing (SKIP_VERIFY=false) and preserves target
INSTALL_DIR_8="${TMP_ROOT}/install-8"
mkdir -p "$INSTALL_DIR_8"
printf 'OLD_GOOD_BINARY\n' > "${INSTALL_DIR_8}/my-tool-nocheck"
chmod 0755 "${INSTALL_DIR_8}/my-tool-nocheck"
if run_with_scripts "INSTALL_DIR='${INSTALL_DIR_8}' SKIP_VERIFY=false install_binary 'my-tool-nocheck' '${BASE_URL}/v1.1.0/my-tool-nocheck' 'v1.1.0'"; then
    echo "FAIL: Test 8 - install_binary should fail when checksums.txt is missing" >&2
    FAILURES=$((FAILURES + 1))
else
    echo "PASS: Test 8a - install_binary returns non-zero on missing checksums.txt"
fi
assert_file_content "${INSTALL_DIR_8}/my-tool-nocheck" "OLD_GOOD_BINARY" "Test 8b - existing binary preserved on missing checksums.txt"
assert_no_temp_files "$INSTALL_DIR_8" "Test 8c - no temp files left behind on missing checksums.txt"

# Test 9: install_binary succeeds when checksum is valid and atomically replaces target
INSTALL_DIR_9="${TMP_ROOT}/install-9"
mkdir -p "$INSTALL_DIR_9"
printf 'OLD_GOOD_BINARY\n' > "${INSTALL_DIR_9}/my-tool"
if run_with_scripts "INSTALL_DIR='${INSTALL_DIR_9}' SKIP_VERIFY=false install_binary 'my-tool' '${BASE_URL}/v1.0.0/my-tool' 'v1.0.0'"; then
    echo "PASS: Test 9a - install_binary succeeds with valid checksum"
else
    echo "FAIL: Test 9a - install_binary should succeed with valid checksum" >&2
    FAILURES=$((FAILURES + 1))
fi
assert_file_content "${INSTALL_DIR_9}/my-tool" "$(cat "$SAMPLE_BIN")" "Test 9b - target binary replaced with verified content"
if [[ ! -x "${INSTALL_DIR_9}/my-tool" ]]; then
    echo "FAIL: Test 9c - installed binary is not executable" >&2
    FAILURES=$((FAILURES + 1))
fi
assert_no_temp_files "$INSTALL_DIR_9" "Test 9d - no temp files left behind after install"

# Test 10: --skip-verify flag via parse_args enables install_binary without checksums.txt
INSTALL_DIR_10="${TMP_ROOT}/install-10"
mkdir -p "$INSTALL_DIR_10"
if run_with_scripts "parse_args --install-dir '${INSTALL_DIR_10}' --version v1.1.0 --skip-verify && install_binary 'my-tool-nocheck' '${BASE_URL}/v1.1.0/my-tool-nocheck'"; then
    echo "PASS: Test 10a - --skip-verify allows install_binary without checksums.txt"
else
    echo "FAIL: Test 10a - --skip-verify should allow install_binary without checksums.txt" >&2
    FAILURES=$((FAILURES + 1))
fi
assert_file_content "${INSTALL_DIR_10}/my-tool-nocheck" "$(cat "${WEB_ROOT}/v1.1.0/my-tool-nocheck")" "Test 10b - binary installed with --skip-verify"

# Test 10b: install_binary without security-verification.sh sourced also fails closed and verifies checksums
INSTALL_DIR_10B="${TMP_ROOT}/install-10b"
mkdir -p "$INSTALL_DIR_10B"
printf 'OLD_GOOD_BINARY\n' > "${INSTALL_DIR_10B}/my-tool-badhash"
if bash -c "set -euo pipefail; export GITHUB_RELEASES='${BASE_URL}'; source '${INSTALL_SH}'; INSTALL_DIR='${INSTALL_DIR_10B}' SKIP_VERIFY=false install_binary 'my-tool-badhash' '${BASE_URL}/v1.3.0/my-tool-badhash' 'v1.3.0'" >/dev/null 2>&1; then
    echo "FAIL: Test 10b - standalone install_binary should fail on bad checksum" >&2
    FAILURES=$((FAILURES + 1))
else
    echo "PASS: Test 10b - standalone install_binary fails closed on bad checksum"
fi
assert_file_content "${INSTALL_DIR_10B}/my-tool-badhash" "OLD_GOOD_BINARY" "Test 10c - standalone install_binary preserves existing binary on bad checksum"
if bash -c "set -euo pipefail; export GITHUB_RELEASES='${BASE_URL}'; source '${INSTALL_SH}'; INSTALL_DIR='${INSTALL_DIR_10B}' SKIP_VERIFY=false install_binary 'my-tool' '${BASE_URL}/v1.0.0/my-tool' 'v1.0.0'" >/dev/null 2>&1; then
    echo "PASS: Test 10d - standalone install_binary succeeds with valid checksum"
else
    echo "FAIL: Test 10d - standalone install_binary should succeed with valid checksum" >&2
    FAILURES=$((FAILURES + 1))
fi
assert_file_content "${INSTALL_DIR_10B}/my-tool" "$(cat "$SAMPLE_BIN")" "Test 10e - standalone install_binary places verified binary"

# Test 11: install_from_source fails closed when cargo is missing from PATH
EMPTY_BIN="${TMP_ROOT}/empty-bin"
mkdir -p "$EMPTY_BIN"
if bash -c "set -euo pipefail; source '${INSTALL_SH}'; PATH='${EMPTY_BIN}'; export PATH; install_from_source 'terraphim-agent' 'v1.0.0'" >/dev/null 2>&1; then
    echo "FAIL: Test 11 - install_from_source should fail non-zero when cargo is missing" >&2
    FAILURES=$((FAILURES + 1))
else
    echo "PASS: Test 11 - install_from_source fails closed when cargo is missing"
fi

# Test 12: install_from_source invokes cargo install when cargo is available, and propagates failure
FAKE_CARGO_ROOT="${TMP_ROOT}/cargo-prefix"
FAKE_INSTALL_BIN="${FAKE_CARGO_ROOT}/bin"
FAKE_TOOLS_BIN="${TMP_ROOT}/fake-tools"
CARGO_LOG="${TMP_ROOT}/cargo.args"
mkdir -p "$FAKE_INSTALL_BIN" "$FAKE_TOOLS_BIN"

cat > "${FAKE_TOOLS_BIN}/cargo" << 'EOF'
#!/bin/bash
set -euo pipefail
echo "$*" > "${CARGO_LOG_FILE}"
if [[ "${FAIL_CARGO:-0}" == "1" ]]; then
    exit 1
fi
root_dir=""
pkg=""
prev=""
for arg in "$@"; do
    if [[ "$prev" == "--root" ]]; then
        root_dir="$arg"
        prev=""
        continue
    fi
    if [[ "$arg" == "--root" ]]; then
        prev="--root"
        continue
    fi
    if [[ "$arg" != "install" && "$arg" != --* && -z "$pkg" && "$prev" != "--version" ]]; then
        pkg="$arg"
    fi
    prev="$arg"
done
if [[ -n "$root_dir" && -n "$pkg" ]]; then
    mkdir -p "${root_dir}/bin"
    printf '#!/bin/sh\necho "built %s"\n' "$pkg" > "${root_dir}/bin/${pkg}"
    chmod 0755 "${root_dir}/bin/${pkg}"
fi
EOF
chmod 0755 "${FAKE_TOOLS_BIN}/cargo"

if bash -c "set -euo pipefail; source '${INSTALL_SH}'; export PATH='${FAKE_TOOLS_BIN}':\"\$PATH\"; export INSTALL_DIR='${FAKE_INSTALL_BIN}'; export CARGO_LOG_FILE='${CARGO_LOG}'; install_from_source 'terraphim-agent' 'v1.0.0'" >/dev/null 2>&1; then
    echo "PASS: Test 12a - install_from_source succeeds when cargo install succeeds"
else
    echo "FAIL: Test 12a - install_from_source failed when cargo install succeeded" >&2
    FAILURES=$((FAILURES + 1))
fi

if [[ ! -x "${FAKE_INSTALL_BIN}/terraphim-agent" ]]; then
    echo "FAIL: Test 12b - cargo install did not produce binary in INSTALL_DIR" >&2
    FAILURES=$((FAILURES + 1))
fi

if bash -c "set -euo pipefail; source '${INSTALL_SH}'; export PATH='${FAKE_TOOLS_BIN}':\"\$PATH\"; export INSTALL_DIR='${FAKE_INSTALL_BIN}'; export CARGO_LOG_FILE='${CARGO_LOG}'; export FAIL_CARGO=1; install_from_source 'terraphim-agent' 'v1.0.0'" >/dev/null 2>&1; then
    echo "FAIL: Test 12c - install_from_source should fail non-zero when cargo install fails" >&2
    FAILURES=$((FAILURES + 1))
else
    echo "PASS: Test 12c - install_from_source fails closed when cargo install fails"
fi

if [[ "$FAILURES" -gt 0 ]]; then
    echo "FAILED: ${FAILURES} assertion(s) failed" >&2
    exit 1
fi

echo "ALL TESTS PASSED"
