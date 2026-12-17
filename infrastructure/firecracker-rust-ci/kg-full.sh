# Loaded by the networkless /kg-init from the operator-built root, never from the job.
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_BUILD_JOBS=4 CARGO_PROFILE_TEST_DEBUG=0
export RUSTFLAGS='-C link-arg=-fno-use-linker-plugin'
export CC=gcc AR=ar CFLAGS=-fno-use-linker-plugin

run_phase() {
    case $1 in
        warm)
            cargo clippy --locked --workspace --all-targets -- -D warnings
            cargo build --locked --workspace
            cargo test --locked --workspace --no-run
            # Remove every placeholder target and source; retain dependencies only.
            for member in crates/*; do cargo clean --locked -p "${member##*/}"; done
            rm -rf /work/project/crates
            ;;
        build)
            cp -R /source/. /work/project/
            rustdoc --version
            rg --version
            cargo fmt --all -- --check
            echo KG_CHECK_OK 0
            cargo clippy --workspace --all-targets -- -D warnings
            echo KG_CHECK_OK 1
            cargo build --workspace
            echo KG_CHECK_OK 2
            echo compiled > /work/marker
            ;;
        test)
            [[ $(</work/marker) == compiled ]]
            cargo test --workspace --no-fail-fast
            echo KG_CHECK_OK 3
            ;;
        *) return 64 ;;
    esac
}
