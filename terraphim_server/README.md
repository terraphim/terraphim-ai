Axum Server for Terraphim AI
============================
This is the Axum server for Terraphim AI. It is a simple server that serves /config and /search API endpoints.

Note: axum have it's own default/settings.toml file to configure the server depending on the device capabilities.
it will copy default/settings.toml to ~/.config/terraphim/settings.toml if it doesn't exist on MacOS and Linux.

To build locally, run:
```bash
earthly +save-fe-local
cargo build
```

Config endpoint security
------------------------
`GET/POST /config`, `GET /config/schema` and `POST /config/selected_role` are
the config plane and are guarded separately from the search API (issue #3543).

| Variable | Effect |
|----------|--------|
| `TERRAPHIM_SERVER_API_KEY` | Bearer key required on every config request (`Authorization: Bearer <key>`). Wrong or missing key: 401. |
| `TERRAPHIM_SERVER_ALLOW_UNAUTHENTICATED_LOOPBACK=1` | Developer opt-in: with no key set and a loopback bind only, config requests need no key. Logged at warn on start. Ignored (403) on any other bind. |
| `TERRAPHIM_SERVER_CORS_ORIGINS` | Comma-separated CORS allow-list. Default: `tauri://localhost`, `http://tauri.localhost`, `https://tauri.localhost`. Wildcards are dropped; credentials are never allowed. |

With no key and no opt-in, every config request is refused with 403.

Responses replace every field whose name contains `api_key`, `secret` or
`token` (at any depth, including role `extra` maps) with `"[REDACTED]"`. Sending
`"[REDACTED]"` back keeps the stored value; sending it where nothing is stored
is a 400.

`GET /config` returns an `ETag`. `POST /config` and `POST /config/selected_role`
require `If-Match` with that value: missing is 428, stale is 412 (`*` and weak
tags are not accepted). A write is validated (`selected_role` and
`default_role` must be configured roles, else 400), persisted (500 on failure,
running config unchanged) and only then applied.

```bash
KEY=...   # the value of TERRAPHIM_SERVER_API_KEY
ETAG=$(curl -si -H "Authorization: Bearer $KEY" http://localhost:8000/config \
  | awk 'tolower($1)=="etag:"{print $2}' | tr -d '\r')
curl -X POST -H "Authorization: Bearer $KEY" -H "If-Match: $ETAG" \
  -H 'Content-Type: application/json' \
  -d '{"selected_role":"Default"}' http://localhost:8000/config/selected_role
```
