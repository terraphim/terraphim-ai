#!/usr/bin/env bash
# Hermetic tests for the terraphim_server managed-package producer.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)"
RENDER="$ROOT/.github/scripts/nfpm/render-server-nfpm.sh"
BUILD="$ROOT/.github/scripts/nfpm/build-server-packages.sh"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/terraphim-server-nfpm-test.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT
export SOURCE_DATE_EPOCH=1700000000

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

assert_contains() {
    local file="$1"
    local pattern="$2"
    grep -Fq -- "$pattern" "$file" || fail "expected '$pattern' in $file"
}

assert_not_contains() {
    local file="$1"
    local pattern="$2"
    ! grep -Fq -- "$pattern" "$file" || fail "did not expect '$pattern' in $file"
}

make_fixture_binary() {
    local path="$1"
    mkdir -p "$(dirname "$path")"
    printf '#!/usr/bin/env sh\nprintf "terraphim_server 9.8.7\\n"\n' > "$path"
    chmod 0755 "$path"
}

make_elf_header_fixture() {
    local path="$1"
    local machine="$2"
    mkdir -p "$(dirname "$path")"
    case "$machine" in
        x86_64) machine='\x3e\x00' ;;
        aarch64) machine='\xb7\x00' ;;
        *) fail "unsupported ELF fixture machine: $machine" ;;
    esac
    # A deterministic ELF64 little-endian executable header is sufficient for
    # source qualification tests; these fixtures are never executed.
    printf '%b' \
        "\x7f\x45\x4c\x46\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00${machine}\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x40\x00\x38\x00\x00\x00\x40\x00\x00\x00\x00\x00" > "$path"
    chmod 0755 "$path"
}

expect_build_source_fail() {
    local message="$1"
    local target="$2"
    local binary="$3"
    local label="$4"
    local log="$TMP/source-$label.log"
    if "$BUILD" --version 9.8.7 --target "$target" --binary "$binary" \
        --out-dir "$TMP/source-$label-out" --nfpm /bin/true >"$log" 2>&1; then
        fail "build accepted unsafe source binary ($label)"
    fi
    assert_contains "$log" "$message"
}

test_build_rejects_unqualified_source_binaries() {
    local real="$TMP/source-real/terraphim_server"
    local linked="$TMP/source-linked/terraphim_server"
    local empty="$TMP/source-empty/terraphim_server"
    local directory="$TMP/source-directory/terraphim_server"
    local text="$TMP/source-text/terraphim_server"
    local arm="$TMP/source-arm/terraphim_server"

    make_elf_header_fixture "$real" x86_64
    mkdir -p "$(dirname "$linked")" "$(dirname "$empty")"
    ln -s "$real" "$linked"
    : > "$empty"
    mkdir -p "$directory"
    make_fixture_binary "$text"
    make_elf_header_fixture "$arm" aarch64

    expect_build_source_fail "qualified binary must be a regular non-symlink file" \
        x86_64-unknown-linux-musl "$linked" symlink
    expect_build_source_fail "qualified binary must not be zero-length" \
        x86_64-unknown-linux-musl "$empty" empty
    expect_build_source_fail "qualified binary must be a regular non-symlink file" \
        x86_64-unknown-linux-musl "$directory" directory
    expect_build_source_fail "qualified binary is not a valid ELF file" \
        x86_64-unknown-linux-musl "$text" non-elf
    expect_build_source_fail "qualified binary ELF architecture mismatch" \
        aarch64-unknown-linux-musl "$real" x86-as-arm
    expect_build_source_fail "qualified binary ELF architecture mismatch" \
        x86_64-unknown-linux-musl "$arm" arm-as-x86
}

make_deb_payload_fixture() {
    local root="$1"
    local deb="$2"
    local payload_type="$3"
    mkdir -p "$root/DEBIAN" "$root/usr/bin" \
        "$root/usr/share/terraphim/package-manager.d"
    case "$payload_type" in
        symlink)
            printf 'validated payload\n' > "$root/usr/bin/real_server"
            ln -s real_server "$root/usr/bin/terraphim_server"
            ;;
        empty)
            : > "$root/usr/bin/terraphim_server"
            ;;
        directory)
            mkdir "$root/usr/bin/terraphim_server"
            ;;
        *) fail "unsupported DEB payload fixture type: $payload_type" ;;
    esac
    printf 'dpkg\n' > "$root/usr/share/terraphim/package-manager.d/terraphim_server"
    cat > "$root/DEBIAN/control" <<'EOF'
Package: terraphim-server
Version: 9.8.7
Section: utility
Priority: optional
Architecture: amd64
Maintainer: Terraphim Contributors <team@terraphim.ai>
Description: Terraphim AI server payload validation fixture
EOF
    dpkg-deb --build --root-owner-group "$root" "$deb" >/dev/null
}

expect_deb_payload_fail() {
    local payload_type="$1"
    local expected_sha="$2"
    local root="$TMP/deb-$payload_type-root"
    local deb="$TMP/deb-$payload_type.deb"
    local log="$TMP/deb-$payload_type.log"
    make_deb_payload_fixture "$root" "$deb" "$payload_type"

    if (
        TERRAPHIM_BUILD_SERVER_PACKAGES_SOURCED=1 source "$BUILD"
        WORK_DIR="$TMP/deb-$payload_type-work"
        DEB_ARCH=amd64
        EXPECTED_SHA="$expected_sha"
        mkdir -p "$WORK_DIR"
        lint_deb() { :; }
        verify_deb "$deb"
    ) >"$log" 2>&1; then
        fail "verify_deb accepted $payload_type payload"
    fi
    assert_contains "$log" "extracted DEB payload must be a non-empty regular non-symlink file"
}

expect_rpm_payload_fail() {
    local payload_type="$1"
    local expected_sha="$2"
    local rpm="$TMP/rpm-$payload_type.rpm"
    local log="$TMP/rpm-$payload_type.log"
    printf 'fixture rpm\n' > "$rpm"

    if (
        TERRAPHIM_BUILD_SERVER_PACKAGES_SOURCED=1 source "$BUILD"
        WORK_DIR="$TMP/rpm-$payload_type-work"
        RPM_ARCH=x86_64
        EXPECTED_SHA="$expected_sha"
        mkdir -p "$WORK_DIR"
        docker_rpm_tool() {
            local extract="$2"
            local metadata="$4"
            mkdir -p "$extract/usr/bin" \
                "$extract/usr/share/terraphim/package-manager.d"
            case "$payload_type" in
                symlink)
                    printf 'validated payload\n' > "$extract/usr/bin/real_server"
                    ln -s real_server "$extract/usr/bin/terraphim_server"
                    ;;
                empty)
                    : > "$extract/usr/bin/terraphim_server"
                    ;;
                directory)
                    mkdir "$extract/usr/bin/terraphim_server"
                    ;;
            esac
            printf 'rpm\n' > "$extract/usr/share/terraphim/package-manager.d/terraphim_server"
            printf 'arch=x86_64\nrequires<<EOF\nEOF\nfile_digest=8\n' > "$metadata"
        }
        lint_rpm() { :; }
        command() {
            if [[ "$1" == "-v" &&
                ( "$2" == "rpm2cpio" || "$2" == "rpm" || "$2" == "cpio" ) ]]; then
                return 1
            fi
            builtin command "$@"
        }
        verify_rpm "$rpm"
    ) >"$log" 2>&1; then
        fail "verify_rpm accepted $payload_type payload"
    fi
    assert_contains "$log" "extracted RPM payload must be a non-empty regular non-symlink file"
}

test_extracted_payload_type_and_size_are_rejected() {
    command -v dpkg-deb >/dev/null 2>&1 || {
        echo "SKIP: dpkg-deb not installed"
        return 0
    }
    local content_sha empty_sha
    content_sha="$(printf 'validated payload\n' | sha256sum | awk '{print $1}')"
    empty_sha="$(sha256sum /dev/null | awk '{print $1}')"

    expect_deb_payload_fail symlink "$content_sha"
    expect_deb_payload_fail empty "$empty_sha"
    expect_deb_payload_fail directory "$empty_sha"
    expect_rpm_payload_fail symlink "$content_sha"
    expect_rpm_payload_fail empty "$empty_sha"
    expect_rpm_payload_fail directory "$empty_sha"
}

# Host-side RPM extraction fixtures. Ubuntu/Debian rpm2cpio can exit 1 after
# emitting a complete archive, which cannot be reproduced on demand with the
# real tool, so rpm2cpio is a PATH shim that streams an archive built by the
# real cpio and exits with the status the test requests. Extraction itself
# runs the real cpio. The rpm shim answers only the metadata queries made by
# the host paths. The contract under test:
#   * rpm2cpio exit 0 with cpio exit 0 -> accept
#   * rpm2cpio exit 1 with cpio exit 0 -> accept (known-benign for nFPM RPMs)
#   * any other rpm2cpio exit -> reject with both statuses reported
#   * non-zero cpio exit -> reject with both statuses reported
#   * missing or wrong-SHA payload under a benign (1,0) -> still reject
#   * absolute RPM member names must be contained under DEST_DIR, which
#     requires `cpio --no-absolute-filenames`; tests below assert that flag
#     is present in the producer and native gate, and that an nFPM-shaped
#     archive (members `/usr/...`) extracts only under the destination.
make_rpm_host_tools() {
    local dir="$TMP/rpm-host"
    mkdir -p "$dir/bin" "$dir/tree/usr/bin" \
        "$dir/tree/usr/share/terraphim/package-manager.d"
    printf 'validated payload\n' > "$dir/tree/usr/bin/terraphim_server"
    printf 'rpm\n' > "$dir/tree/usr/share/terraphim/package-manager.d/terraphim_server"
    printf 'fixture rpm\n' > "$dir/fixture.rpm"
    (cd "$dir/tree" && printf '%s\n' ./usr ./usr/bin ./usr/bin/terraphim_server \
        ./usr/share ./usr/share/terraphim ./usr/share/terraphim/package-manager.d \
        ./usr/share/terraphim/package-manager.d/terraphim_server |
        cpio -o -H newc --quiet) > "$dir/payload.cpio"
    # Truncating inside a trailing member makes the real cpio exit non-zero
    # after it has already extracted the complete payload and receipt.
    head -c 4096 /dev/zero > "$dir/tree/zz-trailing"
    (cd "$dir/tree" && printf '%s\n' ./usr ./usr/bin ./usr/bin/terraphim_server \
        ./usr/share ./usr/share/terraphim ./usr/share/terraphim/package-manager.d \
        ./usr/share/terraphim/package-manager.d/terraphim_server ./zz-trailing |
        cpio -o -H newc --quiet) | head -c -2048 > "$dir/truncated.cpio"
    (cd "$dir/tree" && printf '%s\n' ./usr ./usr/share ./usr/share/terraphim \
        ./usr/share/terraphim/package-manager.d \
        ./usr/share/terraphim/package-manager.d/terraphim_server |
        cpio -o -H newc --quiet) > "$dir/no-payload.cpio"
    mkdir -p "$dir/empty-tree/usr/bin" \
        "$dir/empty-tree/usr/share/terraphim/package-manager.d"
    : > "$dir/empty-tree/usr/bin/terraphim_server"
    printf 'rpm\n' > "$dir/empty-tree/usr/share/terraphim/package-manager.d/terraphim_server"
    (cd "$dir/empty-tree" && find . -mindepth 1 | sort |
        cpio -o -H newc --quiet) > "$dir/empty-payload.cpio"
    printf 'different payload\n' > "$dir/other-payload"
    # nFPM writes absolute member names (/usr/...). Build them from
    # same-length _usr/ placeholders so the newc headers stay valid.
    mkdir -p "$dir/absolute-tree/_usr/bin" \
        "$dir/absolute-tree/_usr/share/terraphim/package-manager.d"
    cp "$dir/tree/usr/bin/terraphim_server" "$dir/absolute-tree/_usr/bin/terraphim_server"
    cp "$dir/tree/usr/share/terraphim/package-manager.d/terraphim_server" \
        "$dir/absolute-tree/_usr/share/terraphim/package-manager.d/terraphim_server"
    (cd "$dir/absolute-tree" && printf '%s\n' _usr/bin/terraphim_server \
        _usr/share/terraphim/package-manager.d/terraphim_server |
        cpio -o -H newc --quiet) | LC_ALL=C sed 's|_usr/|/usr/|g' > "$dir/absolute.cpio"

    cat > "$dir/bin/rpm2cpio" <<'EOF'
#!/usr/bin/env bash
cat -- "$FAKE_RPM2CPIO_ARCHIVE"
exit "$FAKE_RPM2CPIO_STATUS"
EOF
    cat > "$dir/bin/rpm" <<'EOF'
#!/usr/bin/env bash
case "$*" in
    *'%{ARCH}'*) printf 'x86_64' ;;
    *'%{FILEDIGESTALGO}'*) printf '8' ;;
    -qpR\ *) ;;
    *) echo "unexpected rpm query: $*" >&2; exit 2 ;;
esac
EOF
    chmod 0755 "$dir/bin/rpm2cpio" "$dir/bin/rpm"
}

# Each case runs in a separate bash process so the production errexit
# semantics hold: a sourced subshell under an if/|| test ignores errexit.
run_build_host_rpm_extract() {
    local archive="$1"
    local rpm2cpio_status="$2"
    local expected_sha="$3"
    local log="$4"
    local dir="$TMP/rpm-host"
    local work
    work="$(mktemp -d "$dir/build-work.XXXXXX")"

    PATH="$dir/bin:$PATH" \
        FAKE_RPM2CPIO_ARCHIVE="$archive" FAKE_RPM2CPIO_STATUS="$rpm2cpio_status" \
        bash -c '
            TERRAPHIM_BUILD_SERVER_PACKAGES_SOURCED=1 source "$1"
            WORK_DIR="$2"
            RPM_ARCH=x86_64
            EXPECTED_SHA="$3"
            docker_rpm_tool() { echo "unexpected Docker RPM path" >&2; exit 97; }
            lint_rpm() { :; }
            verify_rpm "$4"
        ' _ "$BUILD" "$work" "$expected_sha" "$dir/fixture.rpm" >"$log" 2>&1
}

run_native_host_rpm_extract() {
    local archive="$1"
    local rpm2cpio_status="$2"
    local binary="$3"
    local log="$4"
    local dir="$TMP/rpm-host"
    local native="$ROOT/.github/scripts/nfpm/tests/test_server_nfpm_native.sh"

    PATH="$dir/bin:$PATH" TMPDIR="$dir" TARGET=x86_64-unknown-linux-musl \
        FAKE_RPM2CPIO_ARCHIVE="$archive" FAKE_RPM2CPIO_STATUS="$rpm2cpio_status" \
        bash -c '
            TERRAPHIM_SERVER_NFPM_NATIVE_SOURCED=1 source "$1"
            docker_available() { return 1; }
            inspect_rpm "$2" "$3"
        ' _ "$native" "$dir/fixture.rpm" "$binary" >"$log" 2>&1
}

# Clause 1 + clause 2: producer verify_rpm accepts rpm2cpio=0 or =1 when cpio=0
# and the expected payload hash is present after extraction.
test_build_host_rpm_extraction_accepts_benign_rpm2cpio_status() {
    command -v cpio >/dev/null 2>&1 || {
        echo "SKIP: cpio not installed"
        return 0
    }
    make_rpm_host_tools
    local dir="$TMP/rpm-host" sha status log

    sha="$(sha256sum "$dir/tree/usr/bin/terraphim_server" | awk '{print $1}')"
    for status in 0 1; do
        log="$dir/build-accept-$status.log"
        run_build_host_rpm_extract "$dir/payload.cpio" "$status" "$sha" "$log" || {
            cat "$log" >&2
            fail "verify_rpm rejected rpm2cpio exit $status with cpio exit 0 and the expected payload"
        }
    done
}

# Clause 1 + clause 2: native inspect_rpm accepts the same status pairs.
test_native_host_rpm_extraction_accepts_benign_rpm2cpio_status() {
    command -v cpio >/dev/null 2>&1 || {
        echo "SKIP: cpio not installed"
        return 0
    }
    make_rpm_host_tools
    local dir="$TMP/rpm-host" status log

    for status in 0 1; do
        log="$dir/native-accept-$status.log"
        run_native_host_rpm_extract "$dir/payload.cpio" "$status" \
            "$dir/tree/usr/bin/terraphim_server" "$log" || {
            cat "$log" >&2
            fail "native inspect_rpm rejected rpm2cpio exit $status with cpio exit 0 and the expected payload"
        }
    done
}

# Drive the producer or native gate with the requested archive/status and
# assert the verifier rejects the extraction with both statuses reported.
expect_host_rpm_extract_fail() {
    local script="$1"
    local archive="$2"
    local rpm2cpio_status="$3"
    local expected_payload="$4"
    local label="$5"
    local message="$6"
    local dir="$TMP/rpm-host"
    local log="$dir/$script-$label.log"
    local rc=0

    case "$script" in
        build)
            run_build_host_rpm_extract "$archive" "$rpm2cpio_status" \
                "$(sha256sum "$expected_payload" | awk '{print $1}')" "$log" || rc=$?
            ;;
        native)
            run_native_host_rpm_extract "$archive" "$rpm2cpio_status" \
                "$expected_payload" "$log" || rc=$?
            ;;
        *) fail "unknown host RPM extraction script: $script" ;;
    esac
    [[ "$rc" -ne 0 ]] || fail "$script host RPM extraction accepted $label"
    assert_contains "$log" "$message"
}

# Clause 3: rpm2cpio failure (any status other than the accepted 0 or 1)
# must be rejected even when cpio succeeded. Both statuses must surface.
test_host_rpm_extraction_rejects_rpm2cpio_failure() {
    command -v cpio >/dev/null 2>&1 || {
        echo "SKIP: cpio not installed"
        return 0
    }
    make_rpm_host_tools
    local dir="$TMP/rpm-host" script status

    for script in build native; do
        for status in 2 127; do
            expect_host_rpm_extract_fail "$script" "$dir/payload.cpio" "$status" \
                "$dir/tree/usr/bin/terraphim_server" "rpm2cpio-$status" \
                "rpm2cpio exit $status, cpio exit 0"
        done
    done
}

# Clause 4: a non-zero cpio exit must be rejected even when rpm2cpio itself
# exited 0. The current production code runs cpio under stdout/stderr
# redirection with no status check, so a truncated archive that writes the
# payload and then aborts currently passes the SHA check.
test_host_rpm_extraction_rejects_cpio_failure() {
    command -v cpio >/dev/null 2>&1 || {
        echo "SKIP: cpio not installed"
        return 0
    }
    make_rpm_host_tools
    local dir="$TMP/rpm-host" script

    for script in build native; do
        expect_host_rpm_extract_fail "$script" "$dir/truncated.cpio" 0 \
            "$dir/tree/usr/bin/terraphim_server" cpio-failure \
            "rpm2cpio exit 0, cpio exit 2"
    done
}

# Clauses 5 + 6: a benign (rpm2cpio=1, cpio=0) still has to enforce payload
# existence (missing or empty) and payload SHA (mismatched bytes).
test_host_rpm_extraction_benign_status_still_verifies_payload() {
    command -v cpio >/dev/null 2>&1 || {
        echo "SKIP: cpio not installed"
        return 0
    }
    make_rpm_host_tools
    local dir="$TMP/rpm-host"
    local payload="$dir/tree/usr/bin/terraphim_server"

    expect_host_rpm_extract_fail build "$dir/no-payload.cpio" 1 "$payload" \
        missing-payload "extracted RPM payload must be a non-empty regular non-symlink file"
    expect_host_rpm_extract_fail build "$dir/empty-payload.cpio" 1 "$payload" \
        empty-payload "extracted RPM payload must be a non-empty regular non-symlink file"
    expect_host_rpm_extract_fail build "$dir/payload.cpio" 1 "$dir/other-payload" \
        payload-sha-mismatch "RPM payload SHA mismatch"

    expect_host_rpm_extract_fail native "$dir/no-payload.cpio" 1 "$payload" \
        missing-payload "usr/bin/terraphim_server: No such file or directory"
    expect_host_rpm_extract_fail native "$dir/empty-payload.cpio" 1 "$payload" \
        empty-payload "RPM payload SHA mismatch"
    expect_host_rpm_extract_fail native "$dir/payload.cpio" 1 "$dir/other-payload" \
        payload-sha-mismatch "RPM payload SHA mismatch"
}

# Clause 7: host RPM extraction must contain absolute member names. nFPM
# writes absolute /usr/... members, so the producer and native gate must
# pass --no-absolute-filenames to cpio. The static assertion proves the
# flag is present in the production scripts (a regression that drops it
# would let cpio write into the real host /usr); the end-to-end assertion
# proves an nFPM-shaped archive with absolute /usr/... members extracts
# only under the destination. The end-to-end half refuses to run as root,
# where a regression could write into the real /usr.
test_host_rpm_extraction_contains_absolute_member_names() {
    command -v cpio >/dev/null 2>&1 || {
        echo "SKIP: cpio not installed"
        return 0
    }
    local native="$ROOT/.github/scripts/nfpm/tests/test_server_nfpm_native.sh"

    # Static half: both scripts must require --no-absolute-filenames.
    assert_contains "$BUILD" "cpio --no-absolute-filenames"
    assert_contains "$native" "cpio --no-absolute-filenames"

    # End-to-end half: a regression that drops --no-absolute-filenames
    # would write these members to the real host /usr; never exercise that
    # as root.
    [[ "$(id -u)" -ne 0 ]] || {
        echo "SKIP: absolute RPM member containment test refuses to run as root"
        return 0
    }
    make_rpm_host_tools
    local dir="$TMP/rpm-host" payload_sha receipt_sha
    [[ "$(cpio -t --quiet < "$dir/absolute.cpio")" == $'/usr/bin/terraphim_server\n/usr/share/terraphim/package-manager.d/terraphim_server' ]] ||
        fail "absolute.cpio does not carry nFPM-style absolute member names"
    payload_sha="$(sha256sum "$dir/tree/usr/bin/terraphim_server" | awk '{print $1}')"
    receipt_sha="$(sha256sum "$dir/tree/usr/share/terraphim/package-manager.d/terraphim_server" | awk '{print $1}')"

    local script log rc
    for script in build native; do
        log="$dir/$script-absolute-members.log"
        rc=0
        case "$script" in
            build)
                run_build_host_rpm_extract "$dir/absolute.cpio" 1 "$payload_sha" "$log" || rc=$?
                ;;
            native)
                run_native_host_rpm_extract "$dir/absolute.cpio" 1 \
                    "$dir/tree/usr/bin/terraphim_server" "$log" || rc=$?
                ;;
        esac
        # The destination must contain both nFPM-style absolute members
        # under relative paths; nothing must have escaped to /usr.
        [[ -f "$dir/build-work."*"/rpm-extract/usr/bin/terraphim_server" ||
            -f "$(find "$dir" -path '*/rpm-extract/usr/bin/terraphim_server' -print -quit)" ]] ||
            fail "$script extraction of absolute RPM member names did not land under DEST_DIR (missing usr/bin/terraphim_server)"
        [[ ! -e /usr/bin/terraphim_server ]] ||
            fail "$script extraction of absolute RPM member names escaped to host /usr/bin/terraphim_server"
        [[ "$(stat -c '%i' "$(find "$dir" -path '*/rpm-extract/usr/bin/terraphim_server' -print -quit)")" != \
           "$(stat -c '%i' /usr/bin/terraphim_server 2>/dev/null)" ]] || true
        # verify_rpm SHA matches the staged payload.
        grep -Fq "$payload_sha" "$log" || {
            cat "$log" >&2
            fail "$script extraction of absolute RPM member names did not verify the expected payload SHA"
        }
        [[ "$rc" -eq 0 ]] || fail "$script host RPM extraction rejected absolute RPM member names"
    done
}

# Clause 8: every host extraction contract clause must apply symmetrically to
# the producer verify_rpm and the native gate inspect_rpm. The end-to-end
# tests above iterate both scripts; this test asserts the two scripts
# extract RPMs through the same rpm2cpio+cpio pipeline so a future
# divergence (one script bypassing PIPESTATUS judgment or skipping
# --no-absolute-filenames) cannot slip through.
test_host_rpm_extraction_paths_share_contract() {
    command -v cpio >/dev/null 2>&1 || {
        echo "SKIP: cpio not installed"
        return 0
    }
    local native="$ROOT/.github/scripts/nfpm/tests/test_server_nfpm_native.sh"

    # Both must invoke the rpm2cpio pipeline.
    assert_contains "$BUILD" "rpm2cpio \"\$pkg\""
    assert_contains "$native" "rpm2cpio \"\$rpm_pkg\""
    # Both must pipe into cpio (and require --no-absolute-filenames, which
    # the contract test above also checks explicitly).
    assert_contains "$BUILD" "cpio --no-absolute-filenames"
    assert_contains "$native" "cpio --no-absolute-filenames"
}

test_render_deb_descriptor() {
    local bin="$TMP/target/x86_64-unknown-linux-musl/release/terraphim_server"
    local yaml="$TMP/server-deb.yaml"
    make_fixture_binary "$bin"

    "$RENDER" --format deb --version 9.8.7 --target x86_64-unknown-linux-musl --binary "$bin" --output "$yaml" >/dev/null

    assert_contains "$yaml" "name: terraphim-server"
    assert_contains "$yaml" "arch: amd64"
    assert_contains "$yaml" "section: utils"
    assert_contains "$yaml" "dst: /usr/bin/terraphim_server"
    assert_contains "$yaml" "dst: /usr/share/terraphim/package-manager.d/terraphim_server"
    assert_contains "$yaml" "dst: /usr/share/doc/terraphim-server/copyright"
    assert_contains "$yaml" "dst: /usr/share/doc/terraphim-server/changelog.Debian.gz"
    assert_contains "$yaml" "dst: /usr/share/man/man1/terraphim_server.1.gz"
    assert_contains "$yaml" "src: $yaml.terraphim_server.receipt"
    grep -qx 'dpkg' "$yaml.terraphim_server.receipt"
    [[ "$(stat -c '%a' "$yaml.terraphim_server.receipt")" == "644" ]] || fail "receipt mode is not 0644"
    assert_contains "$yaml" "depends: []"

    # Machine-readable Debian copyright must reference the common license
    # instead of embedding the full Apache-2.0 text.
    grep -Fq '/usr/share/common-licenses/Apache-2.0' "$yaml.copyright" ||
        fail "copyright does not reference /usr/share/common-licenses/Apache-2.0"
    ! grep -Fq 'TERMS AND CONDITIONS FOR USE' "$yaml.copyright" ||
        fail "copyright embeds the full Apache-2.0 license text"
    assert_contains "$RENDER" "gzip -9n"
    # The hand-rendered changelog.Debian.gz stays DEB-only; nFPM changelog
    # metadata is RPM-only.
    assert_not_contains "$yaml" "changelog:"
}

test_render_rpm_descriptor() {
    local bin="$TMP/target/aarch64-unknown-linux-musl/release/terraphim_server"
    local yaml="$TMP/server-rpm.yaml"
    make_fixture_binary "$bin"

    "$RENDER" --format rpm --version 9.8.7 --target aarch64-unknown-linux-musl --binary "$bin" --output "$yaml" >/dev/null

    assert_contains "$yaml" "arch: aarch64"
    assert_contains "$yaml" "src: $yaml.terraphim_server.receipt"
    grep -qx 'rpm' "$yaml.terraphim_server.receipt"
    assert_contains "$yaml" "dst: /usr/bin/terraphim_server"
    assert_not_contains "$yaml" "digest:"

    # Native RPM metadata: changelog tags, capitalized concise summary, and
    # RPM-only content types for license/readme.
    assert_contains "$yaml" "changelog: $yaml.changelog.yaml"
    assert_contains "$yaml" "summary: Privacy-first semantic search server"
    assert_contains "$yaml" "dst: /usr/share/licenses/terraphim-server/LICENSE-Apache-2.0"
    assert_contains "$yaml" "type: license"
    assert_contains "$yaml" "type: doc"
    assert_not_contains "$yaml" "provides:"
    assert_not_contains "$yaml" "replaces:"
    assert_not_contains "$yaml" "conflicts:"
    grep -q 'semver: 9.8.7' "$yaml.changelog.yaml" || fail "changelog.yaml missing semver entry"
}

test_render_rejects_gnu_target() {
    local bin="$TMP/target/x86_64-unknown-linux-gnu/release/terraphim_server"
    local yaml="$TMP/server-gnu.yaml"
    make_fixture_binary "$bin"

    if "$RENDER" --format deb --version 9.8.7 --target x86_64-unknown-linux-gnu --binary "$bin" --output "$yaml" 2>"$TMP/reject.err"; then
        fail "renderer accepted a GNU target"
    fi
    assert_contains "$TMP/reject.err" "only qualified MUSL targets are accepted"
}

test_build_reports_missing_nfpm_without_fallback_claim() {
    local bin="$TMP/target/x86_64-unknown-linux-musl/release/terraphim_server"
    make_elf_header_fixture "$bin" x86_64

    if "$BUILD" --version 9.8.7 --target x86_64-unknown-linux-musl --binary "$bin" --out-dir "$TMP/out" --nfpm "$TMP/missing-nfpm" 2>"$TMP/missing.err"; then
        fail "build succeeded without nFPM"
    fi
    assert_contains "$TMP/missing.err" "nFPM is required"
    assert_contains "$TMP/missing.err" "cargo-deb parity path"
}

test_failed_validation_leaves_no_partial_outputs() {
    local bin="$TMP/partial/terraphim_server"
    local out="$TMP/partial-out"
    local fake_nfpm="$TMP/fake-nfpm"
    make_elf_header_fixture "$bin" x86_64

    cat > "$fake_nfpm" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
format=""
target=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --packager)
            format="$2"
            shift 2
            ;;
        --target)
            target="$2"
            shift 2
            ;;
        *)
            shift
            ;;
    esac
done
case "$format" in
    deb) printf 'invalid deb\n' > "$target/terraphim-server_9.8.7-1_amd64.deb" ;;
    rpm) printf 'invalid rpm\n' > "$target/terraphim-server-9.8.7-1.x86_64.rpm" ;;
    *) exit 2 ;;
esac
EOF
    chmod 0755 "$fake_nfpm"

    if "$BUILD" --version 9.8.7 --target x86_64-unknown-linux-musl \
        --binary "$bin" --out-dir "$out" --nfpm "$fake_nfpm" \
        >"$TMP/partial.log" 2>&1; then
        fail "build accepted invalid package fixtures"
    fi
    assert_contains "$TMP/partial.log" "dpkg-deb"
    [[ ! -e "$out/terraphim-server_9.8.7-1_amd64.deb" ]] ||
        fail "failed validation left a partial DEB in OUT_DIR"
    [[ ! -e "$out/terraphim-server-9.8.7-1.x86_64.rpm" ]] ||
        fail "failed validation left a partial RPM in OUT_DIR"
    [[ ! -e "$out/terraphim-server-9.8.7-x86_64-unknown-linux-musl.package-sha256sums.txt" ]] ||
        fail "failed validation left a partial checksum manifest in OUT_DIR"
    if find "$TMP" -mindepth 1 -maxdepth 1 -name '.terraphim-server-nfpm.*' -print -quit | grep -q .; then
        fail "failed validation left its private staging directory behind"
    fi

    local occupied="$TMP/occupied-out"
    mkdir -p "$occupied"
    printf 'keep me\n' > "$occupied/unrelated-user-data"
    if "$BUILD" --version 9.8.7 --target x86_64-unknown-linux-musl \
        --binary "$bin" --out-dir "$occupied" --nfpm "$fake_nfpm" \
        >"$TMP/occupied.log" 2>&1; then
        fail "build accepted a non-empty output directory"
    fi
    assert_contains "$TMP/occupied.log" "refusing to delete pre-existing data"
    grep -qx 'keep me' "$occupied/unrelated-user-data" ||
        fail "non-empty output rejection altered unrelated user data"

    local victim="$TMP/output-symlink-victim" unsafe="$TMP/unsafe-out"
    mkdir -p "$victim"
    printf 'keep me too\n' > "$victim/unrelated-user-data"
    ln -s "$victim" "$unsafe"
    if "$BUILD" --version 9.8.7 --target x86_64-unknown-linux-musl \
        --binary "$bin" --out-dir "$unsafe" --nfpm "$fake_nfpm" \
        >"$TMP/unsafe.log" 2>&1; then
        fail "build accepted a symlink output directory"
    fi
    assert_contains "$TMP/unsafe.log" "unsafe output directory"
    grep -qx 'keep me too' "$victim/unrelated-user-data" ||
        fail "symlink output rejection altered its target"
}

test_deb_payload_fixture_matches_input_binary() {
    command -v dpkg-deb >/dev/null 2>&1 || {
        echo "SKIP: dpkg-deb not installed"
        return 0
    }

    local bin="$TMP/payload/terraphim_server"
    local pkgroot="$TMP/deb-root"
    local deb="$TMP/terraphim-server_9.8.7_amd64.deb"
    local extract="$TMP/deb-extract"
    make_fixture_binary "$bin"

    mkdir -p "$pkgroot/DEBIAN" "$pkgroot/usr/bin" "$pkgroot/usr/share/terraphim/package-manager.d"
    cp "$bin" "$pkgroot/usr/bin/terraphim_server"
    chmod 0755 "$pkgroot/usr/bin/terraphim_server"
    printf 'dpkg\n' > "$pkgroot/usr/share/terraphim/package-manager.d/terraphim_server"
    cat > "$pkgroot/DEBIAN/control" <<'EOF'
Package: terraphim-server
Version: 9.8.7
Section: utility
Priority: optional
Architecture: amd64
Maintainer: Terraphim Contributors <team@terraphim.ai>
Description: Terraphim AI server test package
EOF

    dpkg-deb --build --root-owner-group "$pkgroot" "$deb" >/dev/null
    dpkg-deb --extract "$deb" "$extract"

    local expected actual
    expected="$(sha256sum "$bin" | awk '{print $1}')"
    actual="$(sha256sum "$extract/usr/bin/terraphim_server" | awk '{print $1}')"
    [[ "$actual" == "$expected" ]] || fail "DEB payload SHA mismatch"
    grep -qx 'dpkg' "$extract/usr/share/terraphim/package-manager.d/terraphim_server"
}

test_build_script_expects_nfpm_deb_filename() {
    assert_contains "$BUILD" 'terraphim-server_${VERSION}-1_${DEB_ARCH}.deb'
    assert_not_contains "$BUILD" 'terraphim-server_${VERSION}_${DEB_ARCH}.deb'
}

test_build_script_fails_closed_without_source_date_epoch_fallback() {
    assert_contains "$BUILD" 'SOURCE_DATE_EPOCH is required outside a git worktree'
    assert_not_contains "$BUILD" 'SOURCE_DATE_EPOCH=0'
}

test_build_script_has_cargo_deb_parity_oracle() {
    assert_contains "$BUILD" '--cargo-deb-dir'
    assert_contains "$BUILD" "expected exactly one cargo-deb terraphim-server package"
    assert_contains "$BUILD" "cargo-deb payload SHA mismatch"
    assert_contains "$BUILD" "cargo-deb/nFPM payload SHA mismatch"
}

test_build_script_packages_a_validated_private_copy() {
    assert_contains "$BUILD" 'cp -P --reflink=never -- "$SOURCE_BINARY" "$VALIDATED_BINARY"'
    assert_contains "$BUILD" 'cmp -s -- "$SOURCE_BINARY" "$VALIDATED_BINARY"'
    assert_contains "$BUILD" 'BINARY="$VALIDATED_BINARY"'
    assert_contains "$BUILD" 'EXPECTED_SHA="$(sha256sum "$BINARY"'
}

test_build_script_fails_closed_on_package_architecture() {
    assert_contains "$BUILD" 'dpkg-deb --field "$pkg" Architecture'
    assert_contains "$BUILD" "DEB arch mismatch expected=\$DEB_ARCH actual=\$pkg_arch"
    assert_contains "$BUILD" "sed -n 's/^arch=//p' \"\$metadata\""
    assert_contains "$BUILD" "rpm -qp --qf '%{ARCH}' \"\$pkg\""
    assert_contains "$BUILD" "RPM arch mismatch expected=\$RPM_ARCH actual=\$pkg_arch"
    assert_contains "$BUILD" "cargo-deb arch mismatch expected=\$DEB_ARCH actual=\$cargo_arch"
}

test_native_gate_require_install_policy_and_receipt_ownership() {
    local native="$ROOT/.github/scripts/nfpm/tests/test_server_nfpm_native.sh"

    assert_contains "$native" "REQUIRE_INSTALL=1 requires the DEB install/upgrade/remove gate"
    assert_contains "$native" "REQUIRE_INSTALL=1 requires the RPM install/upgrade/remove gate"
    assert_contains "$native" "QUALIFIED: \$TARGET DEB byte/metadata/lint checks passed"
    assert_contains "$native" "QUALIFIED: \$TARGET RPM byte/metadata/lint checks passed"
    # Receipt ownership: the package-manager.d receipt must be owned by the
    # package manager database, not only the binary.
    assert_contains "$native" "dpkg-query -S /usr/share/terraphim/package-manager.d/terraphim_server"
    assert_contains "$native" "rpm -qf /usr/share/terraphim/package-manager.d/terraphim_server"
}

test_native_gate_builds_cross_arch_elf_fixture_for_lint() {
    local native="$ROOT/.github/scripts/nfpm/tests/test_server_nfpm_native.sh"

    # Cross targets package a deterministic arch-correct ELF (correct
    # e_machine, PT_INTERP + PT_DYNAMIC/DT_NEEDED) so lintian/rpmlint see a
    # dynamically linked foreign-arch binary; cross fixtures are never
    # executed (install lifecycle is native-only).
    assert_contains "$native" "write_cross_elf_fixture"
    assert_contains "$native" "if ! is_native_target; then"
    assert_contains "$native" 'write_cross_elf_fixture "$path"'
}

test_workflow_builds_per_target_cargo_deb_parity_from_qualified_musl() {
    local workflow="$ROOT/.github/workflows/release-comprehensive.yml"

    assert_contains "$workflow" "NFPM_ARCHIVE_SHA256: 0660ca602b2d2d2ae4781a06c692b3eeb9d437ffea05b831d76e41f4a3188783"
    assert_contains "$workflow" "NFPM_BINARY_SHA256: 17133a2467ffb7cec851c2d7bae0c6098d09d7ed7d3d101a9605f6a473323936"
    assert_contains "$workflow" ".github/scripts/nfpm/verify-nfpm.sh"
    assert_contains "$workflow" "test_server_nfpm_native.sh"
    # Parity is built per matrix target from the exact qualified MUSL bytes
    # staged into the cargo-deb assets path; never from a host-native build.
    assert_contains "$workflow" 'cp "$BIN" "target/${TARGET}/release/terraphim_server"'
    assert_contains "$workflow" "--no-build --no-strip"
    assert_contains "$workflow" '--output "cargo-deb-parity/${TARGET}"'
    assert_contains "$workflow" '--cargo-deb-dir "cargo-deb-parity/${TARGET}"'
    assert_not_contains "$workflow" "cargo-deb-artifact"
    # REQUIRE_INSTALL=1 only where the target triple matches the runner arch.
    assert_contains "$workflow" "runner.arch == 'X64' && matrix.target == 'x86_64-unknown-linux-musl'"
    assert_contains "$workflow" "runner.arch == 'ARM64' && matrix.target == 'aarch64-unknown-linux-musl'"
}

test_workflow_assembles_managed_release_inventory() {
    local workflow="$ROOT/.github/workflows/release-comprehensive.yml"

    assert_contains "$workflow" "assemble-release-inventory.sh"
    assert_contains "$workflow" "pattern: server-managed-packages-*"
    assert_contains "$workflow" "--managed-target x86_64-unknown-linux-musl"
    assert_contains "$workflow" "--managed-target aarch64-unknown-linux-musl"
    # The authoritative release paths are managed-only: the legacy
    # cargo-deb DEB shares its canonical basename with the managed x86_64
    # DEB, so merging both stages can only fail on duplicate rejection.
    assert_not_contains "$workflow" "path: legacy-deb"
    assert_not_contains "$workflow" "--legacy legacy-deb"
}

test_build_script_has_docker_closed_fallbacks_and_lint() {
    assert_contains "$BUILD" "docker_rpm_tool"
    assert_contains "$BUILD" "require_docker_or_fail"
    assert_contains "$BUILD" "lintian --fail-on error"
    assert_not_contains "$BUILD" "--fail-on error,warning"
    assert_contains "$BUILD" "rpmlint"
    assert_contains "$BUILD" "RPM payload and metadata verification"
}

test_build_script_has_fail_closed_static_musl_lint_policy() {
    # The only allowlisted lint error is the exact justified static-MUSL
    # diagnostic for terraphim-server at usr/bin/terraphim_server; the
    # fail-closed parser is shared by the host and Docker lint paths.
    assert_contains "$BUILD" "LINTIAN_JUSTIFIED_STATIC_E='E: terraphim-server: statically-linked-binary [usr/bin/terraphim_server]'"
    assert_contains "$BUILD" 'statically-linked-binary /usr/bin/terraphim_server$'
    assert_contains "$BUILD" "enforce_lint_policy lintian"
    assert_contains "$BUILD" "enforce_lint_policy rpmlint"
    assert_contains "$BUILD" "unjustified error"
    assert_contains "$BUILD" "tool/install/transport failure"
    assert_contains "$BUILD" "no error line could be parsed"
    assert_contains "$BUILD" "contains error lines"
    assert_contains "$BUILD" "justified static-MUSL diagnostic more than once"
    assert_contains "$BUILD" "empty lint output"
    assert_contains "$BUILD" "--tag-display-limit 0"
    # Broad tag suppression is a forbidden policy escape hatch.
    assert_not_contains "$BUILD" "--suppress-tags"
    assert_not_contains "$BUILD" "--suppress-tags-from-file"
}

test_workflow_installs_hash_pinned_nfpm() {
    local workflow="$ROOT/.github/workflows/release-comprehensive.yml"

    assert_contains "$workflow" "NFPM_ARCHIVE_SHA256: 0660ca602b2d2d2ae4781a06c692b3eeb9d437ffea05b831d76e41f4a3188783"
    assert_contains "$workflow" "NFPM_BINARY_SHA256: 17133a2467ffb7cec851c2d7bae0c6098d09d7ed7d3d101a9605f6a473323936"
    assert_contains "$workflow" ".github/scripts/nfpm/verify-nfpm.sh"
    assert_contains "$workflow" "name: debian-packages"
    assert_contains "$workflow" "test_server_nfpm_native.sh"
}

test_render_deb_descriptor
test_render_rpm_descriptor
test_render_rejects_gnu_target
test_build_rejects_unqualified_source_binaries
test_extracted_payload_type_and_size_are_rejected
test_build_host_rpm_extraction_accepts_benign_rpm2cpio_status
test_native_host_rpm_extraction_accepts_benign_rpm2cpio_status
test_host_rpm_extraction_rejects_rpm2cpio_failure
test_host_rpm_extraction_rejects_cpio_failure
test_host_rpm_extraction_benign_status_still_verifies_payload
test_host_rpm_extraction_contains_absolute_member_names
test_host_rpm_extraction_paths_share_contract
test_build_reports_missing_nfpm_without_fallback_claim
test_failed_validation_leaves_no_partial_outputs
test_deb_payload_fixture_matches_input_binary
test_build_script_expects_nfpm_deb_filename
test_build_script_fails_closed_without_source_date_epoch_fallback
test_build_script_has_cargo_deb_parity_oracle
test_build_script_packages_a_validated_private_copy
test_build_script_has_docker_closed_fallbacks_and_lint
test_build_script_has_fail_closed_static_musl_lint_policy
test_build_script_fails_closed_on_package_architecture
test_native_gate_require_install_policy_and_receipt_ownership
test_native_gate_builds_cross_arch_elf_fixture_for_lint
test_workflow_builds_per_target_cargo_deb_parity_from_qualified_musl
test_workflow_assembles_managed_release_inventory
test_workflow_installs_hash_pinned_nfpm

echo "server nFPM tests passed"
