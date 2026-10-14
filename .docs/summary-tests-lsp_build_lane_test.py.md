# LSP recipe unit tests

`tests/lsp_build_lane_test.py` executes real Python child processes and temporary filesystem operations to verify private log retention, failed-command records, timeout records, safe byte staging, symlink/empty/incorrect-name rejection, and fixed-code CLI failure. It never mocks Cargo compilation or remote release success. The private qualification lane executes these tests before Rust qualification.
