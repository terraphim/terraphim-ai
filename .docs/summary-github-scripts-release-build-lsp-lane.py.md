# Private LSP build recipe

`.github/scripts/release/build_lsp_lane.py` accepts an exact reviewed private source commit and immutable matching tag. It reuses the existing source guard and Rust qualification commands. The qualification lane first runs its real recipe unit tests. Linux builds retain the pinned cross revision; macOS checks both slices and universal output, and explicitly reports unsigned binaries.

Each lane uses a separate Cargo home and target directory. Raw logs and failure receipts remain in the supplied private work directory. Successful public output is restricted to its exact binaries and a receipt of known command names, exit codes, log hashes, source identity, recipe hash and byte hashes. Offline build subprocesses have the source and registry credentials removed. This script has no release API or publication permission.

Tests: `python3 -m unittest -v tests.lsp_build_lane_test`. They exercise real subprocess success, failure, timeout and real filesystem staging/refusal. They do not simulate or claim a successful Cargo release build. Real CI execution requires the reviewed public provenance-control workflow and a dedicated read-only source binding.
