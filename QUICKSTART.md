# Quickstart

Fast paths for getting Terraphim AI running.

## Install (recommended)

```bash
curl -fsSL https://raw.githubusercontent.com/terraphim/terraphim-ai/main/scripts/install.sh | bash
```

## Run from source

```bash
cargo build --workspace
bash scripts/run-dev-server.sh   # loopback mode: 127.0.0.1:8000, no config key
```

The script binds `127.0.0.1` and sets
`TERRAPHIM_SERVER_ALLOW_UNAUTHENTICATED_LOOPBACK=1`. On any other bind set
`TERRAPHIM_SERVER_API_KEY`: the config endpoints refuse requests without it
(see `terraphim_server/README.md`).

## Docs

- mdBook: https://docs.terraphim.ai
- Website: https://terraphim.ai
