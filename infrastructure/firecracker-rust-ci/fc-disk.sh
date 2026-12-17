# Sourced as /kg-workspace by the guest PID 1 in the disposable root clone.
run_phase() {
    case $1 in
        build)
            rustc --edition 2021 -C link-arg=-fno-use-linker-plugin --test /source/disk.rs -o /work/project/disk-tests || return $?
            echo compiled > /work/marker
            ;;
        test)
            [[ $(</work/marker) == compiled ]] || return 1
            /work/project/disk-tests --test-threads=1
            ;;
        *) return 64 ;;
    esac
}
