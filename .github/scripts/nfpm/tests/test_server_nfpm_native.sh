#!/usr/bin/env bash
# Native gate for terraphim_server nFPM packages.
#
# REQUIRE_INSTALL semantics (fail closed):
#   REQUIRE_INSTALL=0  -> install/upgrade/remove lifecycle is skipped with an
#                         explicit qualification message (byte/metadata/lint
#                         checks still run before this point in the gate).
#   REQUIRE_INSTALL=1  -> the install/upgrade/remove lifecycle MUST run.
#                         If the target triple is non-native on this host the
#                         gate fails; there is no successful QUALIFIED skip.
#                         The release workflow must therefore set
#                         REQUIRE_INSTALL=1 only where execution is genuinely
#                         possible and explicitly qualify cross targets with
#                         REQUIRE_INSTALL=0.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)"
BUILD="$ROOT/.github/scripts/nfpm/build-server-packages.sh"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/terraphim-server-nfpm-native.XXXXXX")"
trap 'rm -rf "$TMP"' EXIT

VERSION_OLD="${VERSION_OLD:-0.0.1}"
VERSION_NEW="${VERSION_NEW:-0.0.2}"
TARGET="${TARGET:-x86_64-unknown-linux-musl}"
NFPM_BIN="${NFPM_BIN:-nfpm}"
REQUIRE_INSTALL="${REQUIRE_INSTALL:-1}"
DEB_LIFECYCLE_IMAGE="${DEB_LIFECYCLE_IMAGE:-debian:bookworm-slim}"
RPM_LIFECYCLE_IMAGE="${RPM_LIFECYCLE_IMAGE:-fedora:latest}"

case "$TARGET" in
    x86_64-unknown-linux-musl)
        DEB_ARCH="amd64"
        RPM_ARCH="x86_64"
        NATIVE_MACHINE="x86_64"
        ;;
    aarch64-unknown-linux-musl)
        DEB_ARCH="arm64"
        RPM_ARCH="aarch64"
        NATIVE_MACHINE="aarch64"
        ;;
    *)
        echo "unsupported target for native gate: $TARGET" >&2
        exit 2
        ;;
esac

docker_available() {
    command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1
}

is_native_target() {
    [[ "$(uname -m)" == "$NATIVE_MACHINE" ]]
}

require_install_path() {
    local package_type="$1"
    echo "BLOCKED: $package_type install/upgrade/remove gate requires host root or Docker for native target $TARGET" >&2
    exit 127
}

# Fixture binaries.
#
# Native target: a real dynamically-linked executable compiled with the host
# C compiler (not a shell script: rpmlint E: no-binary; not static: lintian
# E: statically-linked-binary). The native install lifecycle executes it
# (--version must print the new version after upgrade). Compilation is
# deterministic for a fixed compiler/flag set, and the production
# qualified-byte checks still compare exact SHA-256 of whatever input binary
# is provided.
#
# Cross target: a deterministic minimal ELF for the target architecture
# (correct e_machine, PT_INTERP plus PT_DYNAMIC with DT_NEEDED so lintian and
# rpmlint see a dynamically linked foreign-arch binary, PT_GNU_STACK to avoid
# hardening noise). Cross fixtures are never executed: cross-target gates
# QUALIFY byte/metadata/lint only, so deterministic exact bytes are the
# property under test.
make_binary() {
    local path="$1"
    local version="$2"

    mkdir -p "$(dirname "$path")"

    if ! is_native_target; then
        write_cross_elf_fixture "$path"
        return 0
    fi
    local cc_bin=""
    local candidate
    for candidate in "${CC:-}" cc gcc clang; do
        if [[ -n "$candidate" ]] && command -v "$candidate" >/dev/null 2>&1; then
            cc_bin="$candidate"
            break
        fi
    done
    [[ -n "$cc_bin" ]] || {
        echo "BLOCKED: a C compiler (CC/cc/gcc/clang) is required to build the native fixture binary" >&2
        exit 127
    }

    local src="$path.fixture.c"
    cat > "$src" <<'EOF'
#include <stdio.h>
#include <string.h>
int main(int argc, char **argv) {
    if (argc > 1 && strcmp(argv[1], "--version") == 0) {
        printf("terraphim_server %s\n", VERSION);
        return 0;
    }
    fprintf(stderr, "usage: terraphim_server --version\n");
    return 64;
}
EOF
    "$cc_bin" -O2 -s -DVERSION="\"$version\"" -o "$path" "$src"
    rm -f "$src"
    chmod 0755 "$path"
}

inspect_deb() {
    local deb="$1"
    local binary="$2"
    local expected_sha actual_sha deps arch extract

    extract="$TMP/extract-deb-$(basename "$deb")"
    expected_sha="$(sha256sum "$binary" | awk '{print $1}')"
    mkdir -p "$extract"
    dpkg-deb --extract "$deb" "$extract"
    actual_sha="$(sha256sum "$extract/usr/bin/terraphim_server" | awk '{print $1}')"
    [[ "$actual_sha" == "$expected_sha" ]] || {
        echo "DEB payload SHA mismatch expected=$expected_sha actual=$actual_sha" >&2
        exit 1
    }
    grep -qx 'dpkg' "$extract/usr/share/terraphim/package-manager.d/terraphim_server"
    arch="$(dpkg-deb --field "$deb" Architecture)"
    [[ "$arch" == "$DEB_ARCH" ]] || {
        echo "DEB arch mismatch expected=$DEB_ARCH actual=$arch" >&2
        exit 1
    }
    deps="$(dpkg-deb --field "$deb" Depends 2>/dev/null || true)"
    if grep -Eiq '(^|[[:space:],|])((lib)?c6|glibc|gcc-libs|libstdc\+\+|libstdc\+\+6|libgcc|libgcc_s|libgcc-s1)([[:space:],|]|$)' <<<"$deps"; then
        echo "MUSL DEB declares forbidden dependency: $deps" >&2
        exit 1
    fi
}

# Extract a host RPM payload (rpm2cpio | cpio) without masking pipeline
# status: rpm2cpio can exit 1 after a complete cpio archive on
# Ubuntu/Debian nFPM-built RPMs, so a cpio success on a stale stream is not
# extraction truth. Capture both statuses immediately inside the subshell
# that runs the pipeline, accept only rpm2cpio 0 or the known benign 1 with
# cpio 0, and otherwise fail closed with both statuses reported. The
# extracted members carry absolute /usr/... names, so cpio must run with
# --no-absolute-filenames to stay inside DEST_DIR.
run_host_rpm_extract() {
    local rpm_pkg="$1"
    local dest="$2"
    local label="$3"
    local reported
    set +e
    reported="$(
        cd "$dest"
        rpm2cpio "$rpm_pkg" | cpio --no-absolute-filenames -idmv >/dev/null 2>&1
        printf '%s\n%s\n' "${PIPESTATUS[0]}" "${PIPESTATUS[1]}"
    )"
    set -e
    local rpm2cpio_status cpio_status
    rpm2cpio_status="${reported%%$'\n'*}"
    cpio_status="${reported##*$'\n'}"
    case "$rpm2cpio_status" in
        0|1) ;;
        *)
            echo "RPM extraction failed ($label): rpm2cpio exit $rpm2cpio_status, cpio exit $cpio_status" >&2
            return 1
            ;;
    esac
    if [[ "$cpio_status" -ne 0 ]]; then
        echo "RPM extraction failed ($label): rpm2cpio exit $rpm2cpio_status, cpio exit $cpio_status" >&2
        return 1
    fi
}

inspect_rpm() {
    local rpm_pkg="$1"
    local binary="$2"
    local expected_sha actual_sha deps arch extract metadata

    extract="$TMP/extract-rpm-$(basename "$rpm_pkg")"
    metadata="$extract.metadata"
    expected_sha="$(sha256sum "$binary" | awk '{print $1}')"
    mkdir -p "$extract"

    if command -v rpm2cpio >/dev/null 2>&1 && command -v rpm >/dev/null 2>&1 && command -v cpio >/dev/null 2>&1; then
        run_host_rpm_extract "$rpm_pkg" "$extract" "inspect_rpm" || exit 1
        {
            printf 'arch='
            rpm -qp --qf '%{ARCH}' "$rpm_pkg"
            printf '\nrequires<<EOF\n'
            rpm -qpR "$rpm_pkg" 2>/dev/null || true
            printf '\nEOF\nfile_digest='
            rpm -qp --qf '%{FILEDIGESTALGO}' "$rpm_pkg"
            printf '\n'
        } > "$metadata"
    elif docker_available; then
        : > "$metadata"
        docker run --rm \
            -v "$(realpath "$rpm_pkg"):/pkg.rpm:ro" \
            -v "$(realpath "$extract"):/extract" \
            -v "$(realpath "$metadata"):/metadata" \
            "$RPM_LIFECYCLE_IMAGE" \
            sh -euxc '
                if ! command -v rpm2cpio >/dev/null 2>&1 || ! command -v cpio >/dev/null 2>&1; then
                    if command -v dnf >/dev/null 2>&1; then
                        dnf install -y rpm cpio
                    elif command -v microdnf >/dev/null 2>&1; then
                        microdnf install -y rpm cpio
                    else
                        echo "no RPM package manager available in inspection image" >&2
                        exit 127
                    fi
                fi
                cd /extract
                rpm2cpio /pkg.rpm | cpio --no-absolute-filenames -idmv >/dev/null 2>&1
                {
                    printf "arch="
                    rpm -qp --qf "%{ARCH}" /pkg.rpm
                    printf "\nrequires<<EOF\n"
                    rpm -qpR /pkg.rpm || true
                    printf "\nEOF\nfile_digest="
                    rpm -qp --qf "%{FILEDIGESTALGO}" /pkg.rpm
                    printf "\n"
                } > /metadata
                # Container writes are root-owned; keep the host-side cleanup
                # trap able to remove them.
                chmod -R a+rwX /extract /metadata
            '
    else
        echo "BLOCKED: RPM inspection requires host rpm/rpm2cpio/cpio or Docker" >&2
        exit 127
    fi

    actual_sha="$(sha256sum "$extract/usr/bin/terraphim_server" | awk '{print $1}')"
    [[ "$actual_sha" == "$expected_sha" ]] || {
        echo "RPM payload SHA mismatch expected=$expected_sha actual=$actual_sha" >&2
        exit 1
    }
    echo "RPM payload SHA verified: $actual_sha"
    grep -qx 'rpm' "$extract/usr/share/terraphim/package-manager.d/terraphim_server"
    arch="$(sed -n 's/^arch=//p' "$metadata")"
    [[ "$arch" == "$RPM_ARCH" ]] || {
        echo "RPM arch mismatch expected=$RPM_ARCH actual=$arch" >&2
        exit 1
    }
    deps="$(sed -n '/^requires<<EOF$/,/^EOF$/p' "$metadata" | sed '1d;$d')"
    if grep -Eiq '(^|[[:space:],|])((lib)?c6|glibc|gcc-libs|libstdc\+\+|libstdc\+\+6|libgcc|libgcc_s|libgcc-s1)([[:space:],|]|$)' <<<"$deps"; then
        echo "MUSL RPM declares forbidden dependency: $deps" >&2
        exit 1
    fi

    local file_digest
    file_digest="$(sed -n 's/^file_digest=//p' "$metadata")"
    [[ "$file_digest" == "8" ]] || {
        echo "RPM file digest metadata does not prove SHA-256: FILEDIGESTALGO=$file_digest" >&2
        exit 1
    }
}

write_cross_elf_fixture() {
    local path="$1"
    case "$TARGET" in
        aarch64-unknown-linux-musl)
            printf '%b' \
                '\x7f\x45\x4c\x46\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\xb7\x00\x01\x00\x00\x00\x60\x01\x40\x00\x00\x00\x00\x00\x40\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x40\x00\x38\x00\x04\x00\x40\x00\x00\x00\x00\x00\x01\x00\x00\x00\x04\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x40\x00\x00\x00\x00\x00\x00\x00\x40\x00\x00\x00\x00\x00\x85\x01\x00\x00\x00\x00\x00\x00\x85\x01\x00\x00\x00\x00\x00\x00\x00\x10\x00\x00\x00\x00\x00\x00\x03\x00\x00\x00\x04\x00\x00\x00\x60\x01\x00\x00\x00\x00\x00\x00\x60\x01\x40\x00\x00\x00\x00\x00\x60\x01\x40\x00\x00\x00\x00\x00\x1b\x00\x00\x00\x00\x00\x00\x00\x1b\x00\x00\x00\x00\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00\x02\x00\x00\x00\x06\x00\x00\x00\x20\x01\x00\x00\x00\x00\x00\x00\x20\x01\x40\x00\x00\x00\x00\x00\x20\x01\x40\x00\x00\x00\x00\x00\x40\x00\x00\x00\x00\x00\x00\x00\x40\x00\x00\x00\x00\x00\x00\x00\x08\x00\x00\x00\x00\x00\x00\x00\x51\xe5\x74\x64\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x05\x00\x00\x00\x00\x00\x00\x00\x7b\x01\x40\x00\x00\x00\x00\x00\x0a\x00\x00\x00\x00\x00\x00\x00\x0a\x00\x00\x00\x00\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x2f\x6c\x69\x62\x2f\x6c\x64\x2d\x6c\x69\x6e\x75\x78\x2d\x61\x61\x72\x63\x68\x36\x34\x2e\x73\x6f\x2e\x31\x00\x6c\x69\x62\x63\x2e\x73\x6f\x2e\x36\x00' > "$path"
            ;;
        x86_64-unknown-linux-musl)
            printf '%b' \
                '\x7f\x45\x4c\x46\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\x3e\x00\x01\x00\x00\x00\x60\x01\x40\x00\x00\x00\x00\x00\x40\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x40\x00\x38\x00\x04\x00\x40\x00\x00\x00\x00\x00\x01\x00\x00\x00\x04\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x40\x00\x00\x00\x00\x00\x00\x00\x40\x00\x00\x00\x00\x00\x86\x01\x00\x00\x00\x00\x00\x00\x86\x01\x00\x00\x00\x00\x00\x00\x00\x10\x00\x00\x00\x00\x00\x00\x03\x00\x00\x00\x04\x00\x00\x00\x60\x01\x00\x00\x00\x00\x00\x00\x60\x01\x40\x00\x00\x00\x00\x00\x60\x01\x40\x00\x00\x00\x00\x00\x1c\x00\x00\x00\x00\x00\x00\x00\x1c\x00\x00\x00\x00\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00\x02\x00\x00\x00\x06\x00\x00\x00\x20\x01\x00\x00\x00\x00\x00\x00\x20\x01\x40\x00\x00\x00\x00\x00\x20\x01\x40\x00\x00\x00\x00\x00\x40\x00\x00\x00\x00\x00\x00\x00\x40\x00\x00\x00\x00\x00\x00\x00\x08\x00\x00\x00\x00\x00\x00\x00\x51\xe5\x74\x64\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x05\x00\x00\x00\x00\x00\x00\x00\x7c\x01\x40\x00\x00\x00\x00\x00\x0a\x00\x00\x00\x00\x00\x00\x00\x0a\x00\x00\x00\x00\x00\x00\x00\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x2f\x6c\x69\x62\x36\x34\x2f\x6c\x64\x2d\x6c\x69\x6e\x75\x78\x2d\x78\x38\x36\x2d\x36\x34\x2e\x73\x6f\x2e\x32\x00\x6c\x69\x62\x63\x2e\x73\x6f\x2e\x36\x00' > "$path"
            ;;
        *)
            echo "unsupported cross fixture target: $TARGET" >&2
            exit 2
            ;;
    esac
    chmod 0755 "$path"
}

install_upgrade_remove_deb_host() {
    local old_deb="$1"
    local new_deb="$2"

    dpkg -i "$old_deb"
    dpkg-query -S /usr/bin/terraphim_server >/dev/null
    dpkg-query -S /usr/share/terraphim/package-manager.d/terraphim_server >/dev/null
    [[ "$(stat -c '%U:%G %a' /usr/bin/terraphim_server)" == "root:root 755" ]]
    grep -qx 'dpkg' /usr/share/terraphim/package-manager.d/terraphim_server
    dpkg -i "$new_deb"
    terraphim_server --version | grep -F "$VERSION_NEW"
    dpkg -r terraphim-server
    test ! -e /usr/share/terraphim/package-manager.d/terraphim_server
}

install_upgrade_remove_deb_docker() {
    local old_deb="$1"
    local new_deb="$2"

    docker run --rm \
        -v "$(realpath "$old_deb"):/old.deb:ro" \
        -v "$(realpath "$new_deb"):/new.deb:ro" \
        -e VERSION_NEW="$VERSION_NEW" \
        "$DEB_LIFECYCLE_IMAGE" \
        sh -euxc '
            dpkg -i /old.deb
            dpkg-query -S /usr/bin/terraphim_server >/dev/null
            dpkg-query -S /usr/share/terraphim/package-manager.d/terraphim_server >/dev/null
            test "$(stat -c "%U:%G %a" /usr/bin/terraphim_server)" = "root:root 755"
            grep -qx dpkg /usr/share/terraphim/package-manager.d/terraphim_server
            dpkg -i /new.deb
            terraphim_server --version | grep -F "$VERSION_NEW"
            dpkg -r terraphim-server
            test ! -e /usr/share/terraphim/package-manager.d/terraphim_server
        '
}

install_upgrade_remove_rpm_host() {
    local old_rpm="$1"
    local new_rpm="$2"

    rpm -Uvh "$old_rpm"
    rpm -qf /usr/bin/terraphim_server >/dev/null
    rpm -qf /usr/share/terraphim/package-manager.d/terraphim_server >/dev/null
    [[ "$(stat -c '%U:%G %a' /usr/bin/terraphim_server)" == "root:root 755" ]]
    grep -qx 'rpm' /usr/share/terraphim/package-manager.d/terraphim_server
    rpm -Uvh "$new_rpm"
    terraphim_server --version | grep -F "$VERSION_NEW"
    rpm -e terraphim-server
    test ! -e /usr/share/terraphim/package-manager.d/terraphim_server
}

install_upgrade_remove_rpm_docker() {
    local old_rpm="$1"
    local new_rpm="$2"

    docker run --rm \
        -v "$(realpath "$old_rpm"):/old.rpm:ro" \
        -v "$(realpath "$new_rpm"):/new.rpm:ro" \
        -e VERSION_NEW="$VERSION_NEW" \
        "$RPM_LIFECYCLE_IMAGE" \
        sh -euxc '
            if ! command -v rpm >/dev/null 2>&1; then
                if command -v dnf >/dev/null 2>&1; then
                    dnf install -y rpm
                elif command -v microdnf >/dev/null 2>&1; then
                    microdnf install -y rpm
                else
                    echo "no RPM package manager available in lifecycle image" >&2
                    exit 127
                fi
            fi
            rpm -Uvh /old.rpm
            rpm -qf /usr/bin/terraphim_server >/dev/null
            rpm -qf /usr/share/terraphim/package-manager.d/terraphim_server >/dev/null
            test "$(stat -c "%U:%G %a" /usr/bin/terraphim_server)" = "root:root 755"
            grep -qx rpm /usr/share/terraphim/package-manager.d/terraphim_server
            rpm -Uvh /new.rpm
            terraphim_server --version | grep -F "$VERSION_NEW"
            rpm -e terraphim-server
            test ! -e /usr/share/terraphim/package-manager.d/terraphim_server
        '
}

install_upgrade_remove_deb() {
    local old_deb="$1"
    local new_deb="$2"

    if [[ "$REQUIRE_INSTALL" == "0" ]]; then
        if ! is_native_target; then
            echo "QUALIFIED: $TARGET DEB byte/metadata/lint checks passed; install lifecycle skipped for non-native target (REQUIRE_INSTALL=0)"
        else
            echo "SKIP: DEB install/upgrade/remove gate disabled by REQUIRE_INSTALL=0 for native target $TARGET"
        fi
        return 0
    fi

    if ! is_native_target; then
        echo "BLOCKED: REQUIRE_INSTALL=1 requires the DEB install/upgrade/remove gate, but target $TARGET is non-native on $(uname -m); cross-target byte/metadata/lint-only qualification must be requested explicitly with REQUIRE_INSTALL=0" >&2
        exit 1
    fi

    if [[ "$(id -u)" -eq 0 ]] && command -v dpkg >/dev/null 2>&1; then
        install_upgrade_remove_deb_host "$old_deb" "$new_deb"
    elif docker_available; then
        install_upgrade_remove_deb_docker "$old_deb" "$new_deb"
    else
        require_install_path "DEB"
    fi
}

install_upgrade_remove_rpm() {
    local old_rpm="$1"
    local new_rpm="$2"

    if [[ "$REQUIRE_INSTALL" == "0" ]]; then
        if ! is_native_target; then
            echo "QUALIFIED: $TARGET RPM byte/metadata/lint checks passed; install lifecycle skipped for non-native target (REQUIRE_INSTALL=0)"
        else
            echo "SKIP: RPM install/upgrade/remove gate disabled by REQUIRE_INSTALL=0 for native target $TARGET"
        fi
        return 0
    fi

    if ! is_native_target; then
        echo "BLOCKED: REQUIRE_INSTALL=1 requires the RPM install/upgrade/remove gate, but target $TARGET is non-native on $(uname -m); cross-target byte/metadata/lint-only qualification must be requested explicitly with REQUIRE_INSTALL=0" >&2
        exit 1
    fi

    if [[ "$(id -u)" -eq 0 ]] && command -v rpm >/dev/null 2>&1; then
        install_upgrade_remove_rpm_host "$old_rpm" "$new_rpm"
    elif docker_available; then
        install_upgrade_remove_rpm_docker "$old_rpm" "$new_rpm"
    else
        require_install_path "RPM"
    fi
}

main() {
    command -v "$NFPM_BIN" >/dev/null 2>&1 || {
        echo "BLOCKED: nFPM is required for native gate: $NFPM_BIN" >&2
        exit 127
    }

    export SOURCE_DATE_EPOCH=1700000000
    local OLD_BIN="$TMP/v-old/terraphim_server"
    local NEW_BIN="$TMP/v-new/terraphim_server"
    make_binary "$OLD_BIN" "$VERSION_OLD"
    make_binary "$NEW_BIN" "$VERSION_NEW"

    "$BUILD" --version "$VERSION_OLD" --target "$TARGET" --binary "$OLD_BIN" --out-dir "$TMP/out-old" --nfpm "$NFPM_BIN"
    "$BUILD" --version "$VERSION_NEW" --target "$TARGET" --binary "$NEW_BIN" --out-dir "$TMP/out-new-a" --nfpm "$NFPM_BIN"
    "$BUILD" --version "$VERSION_NEW" --target "$TARGET" --binary "$NEW_BIN" --out-dir "$TMP/out-new-b" --nfpm "$NFPM_BIN"

    local OLD_DEB="$TMP/out-old/terraphim-server_${VERSION_OLD}-1_${DEB_ARCH}.deb"
    local NEW_DEB_A="$TMP/out-new-a/terraphim-server_${VERSION_NEW}-1_${DEB_ARCH}.deb"
    local NEW_DEB_B="$TMP/out-new-b/terraphim-server_${VERSION_NEW}-1_${DEB_ARCH}.deb"
    local OLD_RPM="$TMP/out-old/terraphim-server-${VERSION_OLD}-1.${RPM_ARCH}.rpm"
    local NEW_RPM_A="$TMP/out-new-a/terraphim-server-${VERSION_NEW}-1.${RPM_ARCH}.rpm"
    local NEW_RPM_B="$TMP/out-new-b/terraphim-server-${VERSION_NEW}-1.${RPM_ARCH}.rpm"

    inspect_deb "$OLD_DEB" "$OLD_BIN"
    inspect_deb "$NEW_DEB_A" "$NEW_BIN"
    inspect_rpm "$OLD_RPM" "$OLD_BIN"
    inspect_rpm "$NEW_RPM_A" "$NEW_BIN"

    cmp "$NEW_DEB_A" "$NEW_DEB_B"
    cmp "$NEW_RPM_A" "$NEW_RPM_B"

    install_upgrade_remove_deb "$OLD_DEB" "$NEW_DEB_A"
    install_upgrade_remove_rpm "$OLD_RPM" "$NEW_RPM_A"

    echo "server nFPM native gate passed for $TARGET"
}

# Policy regression tests source this script with
# TERRAPHIM_SERVER_NFPM_NATIVE_SOURCED=1 to drive
# install_upgrade_remove_deb/rpm directly on fixture packages.
if [[ "${TERRAPHIM_SERVER_NFPM_NATIVE_SOURCED:-0}" != "1" ]]; then
    main "$@"
fi
