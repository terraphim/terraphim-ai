# scripts/editor_assets.py

Checked import/verification of actual generated editor bundle; exact manifest lock/hash/file-set validation, unsafe paths/symlinks refused, no overwrite of different builds. Keeps WASM binaries out of Git while packaging verified assets.

All six tests and actual122-asset verification pass. Full native UI qualification remains pending.
