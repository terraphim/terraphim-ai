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
| `TERRAPHIM_SERVER_ALLOW_UNAUTHENTICATED_LOOPBACK=1` | Loopback mode: with no key set and a loopback bind only, config requests need no key. Logged at warn on start. Ignored (403) on any other bind. |
| `TERRAPHIM_SERVER_ALLOWED_HOSTS` | Comma-separated host names (port ignored) admitted by the loopback-mode Host guard besides `localhost` and loopback IP literals. |
| `TERRAPHIM_SERVER_CORS_ORIGINS` | Comma-separated CORS allow-list; replaces the default. Default: `tauri://localhost`, `http://tauri.localhost`, `https://tauri.localhost`, `http://localhost:5173`, `http://127.0.0.1:5173` (the desktop Vite dev server). Wildcards are dropped; credentials are never allowed. |

With no key and no opt-in, every config request is refused with 403.

**First-party clients.** The desktop app and every development start path run
the server in loopback mode (`127.0.0.1`, no key, opt-in set); use
`bash scripts/run-dev-server.sh` or `yarn run server:dev` in `desktop/`. A key
is required on any non-loopback bind, including containers and packaged
services: there the opt-in is ignored and config requests without
`TERRAPHIM_SERVER_API_KEY` get 403. The desktop UI never sends a config key:
anything built into its bundle (such as a `VITE_*` variable) is public, so it
only talks to a loopback-mode server. Remote deployments are out of scope for
the browser UI; scripts and services send the key themselves.

**Host guard (DNS rebinding).** In loopback mode a config request whose `Host`
is not `localhost`, a loopback IP literal (`127.0.0.1`, `[::1]`, with or
without port) or a name in `TERRAPHIM_SERVER_ALLOWED_HOSTS` is refused with
403. Without this, a page on an attacker domain that resolves to 127.0.0.1
would be same-origin with the server. With a key set, the key is the guard and
the Host is not checked.

**Content type.** `POST /config` and `POST /config/selected_role` accept only
`Content-Type: application/json` (415 otherwise), so a cross-site HTML form,
which can only send `text/plain`, `application/x-www-form-urlencoded` or
`multipart/form-data`, cannot reach them.

Responses replace every field whose name contains `api_key`, `secret`,
`token`, `password`, `passwd`, `credential`, `private_key`, `access_key`,
`client_key`, `authorization`, `passphrase`, `signing_key`, `encryption_key`,
`webhook_key` or `cookie` (at any depth, including role `extra` and
haystack `extra_parameters` maps) with `"[REDACTED]"`. The key is matched as a
substring after splitting camelCase, mapping `-` and other separators to `_`
and lowercasing, so `apiKey`, `API-KEY` and `db_password` all match while
`author` does not. Sending
`"[REDACTED]"` back keeps the stored value; sending it where nothing is stored
is a 400.

`GET /config` returns an opaque `ETag`: an HMAC-SHA256 of the full config under
a random key drawn once per server process and never logged or stored. It
changes with any change, including a secret-only one, but cannot be used to
check a guess at a redacted secret, and a tag from before a restart no longer
matches (read again). `POST /config` and `POST /config/selected_role`
require `If-Match` with that value: missing is 428, stale is 412 (`*` and weak
tags are not accepted). On 412 the desktop UI re-reads the config once and
shows "configuration changed elsewhere, reloaded"; it does not retry the write. A write is validated (`selected_role` and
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

Terraphim LLM Proxy chat
------------------------

Build the server with the Proxy provider and give the server process the Proxy
origin and its data-plane key. Use HTTPS for a remote origin, or HTTP for a
Proxy running on loopback. Store the key in the server environment.

```sh
cargo build --locked -p terraphim_server --features proxy
export LLM_PROXY_URL=http://127.0.0.1:3456
# Supply LLM_PROXY_API_KEY from the service environment when authentication is enabled.
```

On an existing role, enable chat and set the provider and model. Replace the
example model with an ID returned by the Proxy’s `GET /v1/models`.

```json
{
  "llm_enabled": true,
  "llm_provider": "terraphim_proxy",
  "llm_model": "ollama:qwen2.5:1.5b"
}
```

To keep the model selected by an `auto` Proxy role across turns, create a chat
with `POST /conversations` and include its `conversation_id` in each
`POST /chat` for that role. Creating a new conversation lets the Proxy choose
again. Both JSON and streamed replies use the server's stored conversation ID.
An omitted, unknown or different-role ID takes the stateless path and supplies
no conversation context or Proxy session header.

Send the role name and messages to `POST /chat` for a JSON reply. To stream a
reply, include a fresh UUIDv4 in `request_id` and send
`Accept: text/event-stream`. Stop that generation with `POST /chat/cancel`
and the same `request_id`. The following check stops a turn, completes the next
one, and verifies the model reported by the JSON endpoint.

```sh
python3 scripts/test_chat_stream.py http://127.0.0.1:8000 'Terraphim Engineer' --expect-model 'ollama:qwen2.5:1.5b'
```
