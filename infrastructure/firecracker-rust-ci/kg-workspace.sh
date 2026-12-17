# Loaded by the networkless /kg-init from the operator-built root, never from the job.
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_BUILD_JOBS=4 CARGO_PROFILE_TEST_DEBUG=0
export RUSTFLAGS='-C link-arg=-fno-use-linker-plugin'
export CC=gcc AR=ar CFLAGS=-fno-use-linker-plugin

run_phase() {
    case $1 in
        warm)
            cargo clippy --locked --workspace --all-targets -- -D warnings
            cargo build --locked --workspace
            cargo test --locked --workspace --lib --no-run
            # Remove every placeholder target and source; retain dependencies only.
            for member in crates/*; do cargo clean --locked -p "${member##*/}"; done
            rm -rf /work/project/crates
            ;;
        build)
            cp -R /source/. /work/project/
            cargo fmt --all -- --check
            cargo clippy --workspace --all-targets -- -D warnings
            cargo build --workspace
            echo compiled > /work/marker
            ;;
        test)
            [[ $(</work/marker) == compiled ]]
            cargo test --workspace --lib --no-fail-fast
            ;;
        *) return 64 ;;
    esac
}
