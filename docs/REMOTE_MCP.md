# Remote MCP servers

Luna talks to MCP servers over stdio (local processes) and Streamable HTTP
(remote servers). This page covers the remote side: configuration, OAuth
sign-in, managing servers from the apps, and the HTTP API behind it all.

For the config file shape, see [sample_mcp_config.json](sample_mcp_config.json).

## Configuration

Remote entries live in `mcp_config.json` next to the stdio ones. Add `"url"`
and, optionally, `"headers"` (values support `${env:VAR}` expansion):

```jsonc
"stripe": {
  "type": "http",
  "url": "https://mcp.stripe.com",
  "display_name": "Stripe",
  "headers": { "Authorization": "Bearer ${env:STRIPE_SECRET_KEY}" }
}
```

Notes:

- TLS for remote servers uses the bundled webpki root certificates; corporate /
  self-signed CAs are not supported yet.
- Update the desktop and mobile clients together with the server so new server
  statuses display correctly.
- URLs must be `https` (plain `http` only for `localhost` / `127.0.0.1` / `[::1]`).
  URLs that resolve to private, link-local, CGNAT or unique-local addresses are
  rejected unless `[mcp_oauth] allow_private_mcp_urls = true` in `config.toml`.

## Concurrent tool calls

Tool calls may run concurrently across conversations, including calls to the
same stdio server. For stateful servers that can't handle overlapping requests,
set `"serialize_calls": true` on the entry so its calls run one at a time.

Time spent waiting in that queue doesn't count toward the tool-call timeout.
A call that times out while still queued doesn't restart the server; a call
that times out after being sent restarts it (once), and the next queued call
goes to the restarted server. If a restart fails, the server is shown as
failed and retried in the background.

## OAuth 2.1 sign-in

Remote servers that require a sign-in (Linear, Notion, GitHub, …) use OAuth 2.1
(authorization code + PKCE). The Luna server keeps the tokens
(`<data_dir>/cosmic_llm/mcp_tokens.json`, mode 0600) and clients never see them.
The **client** opens the browser, the provider redirects back to it, and the
client relays the callback to the server over the api_key-authenticated API.

```jsonc
// mcp_config.json
"linear": {
  "type": "http",
  "url": "https://mcp.linear.app/mcp",
  "display_name": "Linear",
  "auth": {}                      // optional: marks it as OAuth up front
}
```

Most providers support dynamic client registration, so `auth` can stay empty.
For a provider that needs a pre-registered app, set
`"auth": {"client_id": "...", "client_secret": "${env:LINEAR_SECRET}", "scope": "read write"}`.
A pre-registered client can sign in through the desktop loopback or paste flow.
To sign in from the mobile app, register `luna://oauth/callback` with the
provider and add `"redirect_uris": ["luna://oauth/callback"]`.

`[mcp_oauth]` in `config.toml` sets the loopback port (default `33418`, redirect
`http://127.0.0.1:33418/callback`) and the sign-in timeout.

`redirect_kind` is `loopback` for desktop (the client listens on the redirect
port), `app` for mobile (`luna://oauth/callback`), or `paste`.

### Server statuses

A remote server reports one of these statuses in `GET /api/mcp-servers` and in
the `mcp_server_updated` WebSocket event:

- `connected`
- `needs_auth` — sign-in required
- `authorizing` — sign-in in progress
- `auth_expired` — the session was rejected; cached tools are still listed, reconnect
- `failed`
- `disabled`

### Signing in with nothing but curl (the paste flow)

```bash
KEY=your-api-key; S=http://127.0.0.1:8080
# 1. Start: returns authorization_url, redirect_uri, flow_id, issuer, expires_at
curl -s -X POST -H "x-api-key: $KEY" -H 'content-type: application/json' \
  -d '{"redirect_kind":"paste"}' $S/api/mcp-servers/linear/oauth/start
# 2. Open authorization_url in a browser and sign in. The browser ends on
#    http://127.0.0.1:33418/callback?code=...&state=... ("can't connect" is fine).
# 3. Paste that address-bar URL back:
curl -s -X POST -H "x-api-key: $KEY" -H 'content-type: application/json' \
  -d '{"callback_url":"http://127.0.0.1:33418/callback?code=...&state=...&iss=..."}' \
  $S/api/mcp-servers/oauth/complete      # → the server entry, "status": "connected"
```

Other OAuth endpoints:

- `POST /api/mcp-servers/{name}/oauth/cancel`
- `POST /api/mcp-servers/{name}/oauth/disconnect` — forget the tokens, back to `needs_auth`
- `POST /api/mcp-servers/{name}/restart`

### When the agent hits a server that needs sign-in

If the agent tries a tool whose server needs a sign-in (`needs_auth` /
`auth_expired`), the call is not made. The model is told to ask the user to
sign in, and the conversation gets an `mcp_auth_required` WebSocket event
(`{conversation_id, server, display_name, tool, status}`, once per server per
run). The apps show it as an "Authorize <server> to continue" card.

## Managing servers from the apps

Remote MCP servers can be added, edited and removed through the API (this is
what the desktop and mobile apps use). Changes are written to `mcp_config.json`:
unknown keys and `${env:VAR}` references are kept, saves are atomic, and a new
file is created with mode 0600. Header values and client secrets are stored in
that file but never returned. Each server connects right away (→ `connected`,
`needs_auth` or `failed`).

- `POST /api/mcp-servers/probe {url, headers?}` →
  `{result: no_auth|oauth|needs_headers|not_mcp|unreachable, tools?, tool_count?, issuer?, scopes?, dcr_supported?, needs_client_id?, suggested_name, suggested_display_name, error?}`.
  Nothing is saved.
- `POST /api/mcp-servers {name, url, display_name?, headers?, auth?: {client_id?, client_secret?, scope?}, enable_for_profiles?: [...]}`
  → `201` with the server entry plus `profiles_with_access` and `profiles_without_access`.
  `name` is `[a-z0-9_-]{1,48}`. `enable_for_profiles` grants each listed profile's
  tools policy access to the server. The grant is stored on the server entry as
  `"tools_policies": [...]` and works in addition to `enabled_mcp`. A policy
  shared by several profiles grants all of them.
- `PATCH /api/mcp-servers/{name} {display_name?, disabled?, url?, headers?}` → the entry.
  `headers` is merged: a string value sets a header and `null` removes it.
  `url` and `headers` can only be changed on http servers.
- `DELETE /api/mcp-servers/{name}` → `204`. This disconnects the server, cancels a
  pending sign-in, deletes its stored OAuth tokens, and removes it from the config.
- `GET /api/mcp-gallery` → curated presets
  (`[{id, display_name, url, auth, description, docs_url, needs_client_id?, client_id_hint?, header_hint?, installed}]`).

Errors are `{error, code}`. The codes are `invalid_name`, `name_taken`,
`invalid_url`, `url_not_allowed`, `invalid_headers`, `env_reference_not_allowed`
(`${env:...}` is only allowed in hand-written config entries), `unknown_profile`,
`not_found`, `not_editable` (a server defined outside `mcp_config.json`, or
url/headers on a stdio server) and `config_write_failed`.
