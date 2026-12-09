# Authentication

Manage server authentication with token persistence, browser OAuth login (MCP 2026-07-28 authorization), automatic token refresh, step-up authorization, and automatic header injection.

---

## Commands

```bash
# Login — starts browser OAuth for HTTP servers that advertise it
email auth login

# Ask for extra scopes (e.g. after an insufficient_scope error)
email auth login --scope "files:write"

# Login with an existing bearer token
echo "$TOKEN" | email auth login

# Login non-interactively with an existing bearer token
echo "$TOKEN" | email auth login --non-interactive

# Login with a structured payload
email auth login --input-json '{"bearer_token": "sk-abc123", "account": "me@example.com"}'

# Check current state (issuer, scopes, expiry, whether refresh is possible)
email auth status

# Clear stored credentials
email auth logout
```

`auth login` resolves credentials in this order:

1. **`--input-json`** — a JSON object with the schema below.
2. **Piped stdin** — `echo "$TOKEN" | email auth login`.
3. **Browser OAuth** — for streamable-HTTP configs (see [Browser-Based OAuth](#browser-based-oauth)).

Pass `--non-interactive` to fail fast when no token is supplied via stdin or `--input-json`. `--scope` (repeatable; space- or comma-separated) applies to browser OAuth only.

### `--input-json` schema

```json
{
  "bearer_token": "<token>",
  "account": "<optional>"
}
```

| Field | Required | Meaning |
|-------|----------|---------|
| `bearer_token` | ✅ | The token sent as `Authorization: Bearer <token>`. |
| `account` | — | Optional account label stored alongside the token. |

---

## MCP Authorization Support Matrix

Status against the [MCP 2026-07-28 authorization specification](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization).

| Area | Status | Notes |
|------|--------|-------|
| Protected Resource Metadata (RFC 9728) | ✅ | `resource_metadata` from the 401 `WWW-Authenticate` challenge (probed with a `POST` of `server/discover`), else `/.well-known/oauth-protected-resource/<path>` then `/.well-known/oauth-protected-resource` |
| PRM `resource` validation (RFC 9728 §3.3) | ✅ | The advertised `resource` must have the endpoint's origin and a path that is the endpoint's or a parent of it; anything else is refused before authorization |
| MCP 2025-03-26 servers (no PRM) | ✅ | With no Protected Resource Metadata and none advertised, the server's origin is treated as its authorization server; without AS metadata, the 2025-03-26 default `/authorize`, `/token`, `/register` endpoints are used |
| AS metadata discovery (RFC 8414 + OIDC) | ✅ | Issuers with a path: `oauth-authorization-server/<path>` → `openid-configuration/<path>` → `<issuer>/.well-known/openid-configuration`; without: `oauth-authorization-server` → `openid-configuration` |
| AS metadata `issuer` validation | ✅ | Must equal the issuer identifier exactly; mismatching documents are refused |
| Multiple authorization servers | ✅ | The one with a pre-registered client wins, else the first listed; registrations and tokens are kept per issuer |
| PKCE S256 | ✅ | Required — servers whose metadata omits `code_challenge_methods_supported` or lacks `S256` are refused |
| `resource` parameter (RFC 8707) | ✅ | Sent on authorization, token, and refresh requests |
| Pre-registered clients | ✅ | `auth.clients.<issuer>`, public or confidential (`client_secret_basic` / `client_secret_post`) |
| Client ID Metadata Documents (SEP-991) | ✅ | `auth.client_metadata_url` when the AS advertises `client_id_metadata_document_supported`; works even when the document is not reachable from the CLI (default loopback redirect) |
| Dynamic Client Registration (deprecated) | ✅ | `application_type: "native"` (SEP-837), `grant_types` include `refresh_token` (SEP-2207); registrations persisted per issuer and reused (SEP-2352) |
| Credential ↔ issuer binding (SEP-2352) | ✅ | Pre-registered and DCR credentials are only ever presented to the issuer they belong to; a new issuer means a new registration |
| `iss` authorization response check (RFC 9207, SEP-2468) | ✅ | A present `iss` must match exactly (no normalization); an absent `iss` is rejected when the AS advertises `authorization_response_iss_parameter_supported`; applies to error responses too |
| Scope selection | ✅ | 401 challenge `scope`, else PRM `scopes_supported`, else omitted; `offline_access` added only when the AS lists it |
| Refresh tokens (SEP-2207) | ✅ | Stored with absolute expiry; refreshed when expired or within 60 s of expiry, or once after a 401; old refresh token kept if not rotated; `invalid_grant` clears the token |
| Step-up on `403 insufficient_scope` (SEP-835, SEP-2350) | ✅ | Interactive re-authorization with the union of previous and challenged scopes (TTY only, not with `--non-interactive`); otherwise an error with the exact `auth login --scope …` to run; bounded retries |
| `client_credentials` grant (OAuth client credentials extension, SEP-1046) | ✅ | `grant_type: client_credentials` in `auth.clients.<issuer>`: tokens are requested without a browser, on `auth login` or automatically on a 401, on expiry and on `insufficient_scope` — works with `--non-interactive` |
| `private_key_jwt` client authentication (RFC 7523) | ✅ | `private_key_file` / `private_key_env` (PEM PKCS#8, EC P-256/P-384, RSA or Ed25519); `aud` is the AS issuer |
| DPoP, workload identity (JWT bearer), enterprise-managed authorization | ❌ | Not supported (optional extensions) |
| Prompting for client credentials interactively | ❌ | Configure `auth.clients` instead |

---

## How It Works

```mermaid
sequenceDiagram
    participant User
    participant CLI as mcp2cli
    participant Auth as OAuth Server
    participant Store as Token Store
    participant Server as MCP Server

    User->>CLI: email auth login
    CLI->>Server: Probe (401 + WWW-Authenticate)
    CLI->>Server: Fetch protected resource metadata
    CLI->>Auth: Fetch + validate AS metadata (issuer, S256)
    Note over CLI,Auth: pre-registered client / CIMD URL / DCR (reused per issuer)
    CLI->>User: Open authorization URL
    User->>Auth: Approve login in browser
    Auth->>CLI: Redirect to loopback callback (code, state, iss)
    CLI->>Auth: Exchange code + PKCE verifier + resource
    Auth-->>CLI: Access token (+ refresh token)
    CLI->>Store: Store token + refresh material for "email"
    CLI-->>User: Authenticated ✓

    Note over User: Later...

    User->>CLI: email search --query "from:boss"
    CLI->>Store: Load token (refresh if expiring)
    CLI->>Server: POST /mcp<br/>Authorization: Bearer …
    Server-->>CLI: Result (or 401 → refresh once → retry)
    CLI-->>User: Output
```

---

## Browser-Based OAuth

For streamable-HTTP servers that implement MCP authorization, `auth login`:

1. Probes the endpoint with an unauthenticated MCP request; a `401` with `WWW-Authenticate: Bearer resource_metadata=…, scope=…` provides the metadata URL and the initial scopes.
2. Fetches the Protected Resource Metadata, checks that its `resource` covers the endpoint, and picks an authorization server. (A server with no metadata at all is treated as an MCP 2025-03-26 server: its origin is the authorization server.)
3. Discovers and validates the authorization server metadata (exact `issuer` match, PKCE `S256`).
4. Picks a client identity (below), binds a loopback redirect, and opens the browser with an authorization-code + PKCE request including the `resource` parameter.
5. Validates the callback (`state`, and `iss` per RFC 9207) before redeeming the code.
6. Stores the access token plus refresh token, absolute expiry, granted scopes, issuer, token endpoint, client id, and resource.

The loopback callback ignores requests to any path other than the redirect URI's (a stray probe on the port can't derail an in-flight login).

```yaml
auth:
  browser_open_command: "xdg-open"    # Linux
  # browser_open_command: "open"      # macOS
```

If you already have a bearer token, pipe it or pass `--input-json`; this bypasses browser OAuth and stores the token directly. `auth login` only reads stdin when you actually pipe something to it — running from a script, CI runner, or IDE terminal with nothing piped falls straight through to browser OAuth rather than blocking.

### Client registration

mcp2cli uses the first option that applies, in the order the specification recommends:

1. **Pre-registered client** — `auth.clients` has an entry whose key is *exactly* the authorization server's issuer.
2. **Client ID Metadata Document** — the authorization server advertises `client_id_metadata_document_supported: true` and `auth.client_metadata_url` is set.
3. **Dynamic Client Registration** (deprecated in MCP 2026-07-28, kept for compatibility) — the authorization server has a `registration_endpoint`.
4. Otherwise `auth login` stops with an error showing the `auth.clients` snippet to add.

#### Pre-registered client

Register an OAuth client with the server's operator (redirect URI `http://127.0.0.1/callback`, or a fixed port if the server requires exact matching), then:

```yaml
auth:
  clients:
    "https://auth.example.com":          # the AS issuer, exactly as in its metadata
      client_id: mcp2cli-acme
      # Confidential clients only — prefer the env var over an inline secret:
      client_secret_env: ACME_OAUTH_CLIENT_SECRET
      # client_secret: "…"
      # The redirect URI registered for this client (omit the port to accept any):
      redirect_uri: http://127.0.0.1:33418/callback
```

Credentials are bound to their issuer: if the server's metadata later names a different authorization server, they are not sent there — mcp2cli falls through to the next option and says so.

#### Machine-to-machine (client credentials)

For CI jobs, services and other unattended use, register a confidential client that is allowed the `client_credentials` grant and set `grant_type`. No browser or user is involved: `auth login` gets a token right away, and any other command gets one by itself when the server answers 401, when the stored token expires, or when the server asks for more scope — also with `--non-interactive`.

```yaml
auth:
  clients:
    "https://auth.example.com":          # the AS issuer, exactly as in its metadata
      client_id: ci-reporting
      grant_type: client_credentials
      # Either a shared secret (client_secret_basic / client_secret_post, by what the AS supports)…
      client_secret_env: REPORTING_CLIENT_SECRET
      # …or a private key for private_key_jwt (RFC 7523), PEM PKCS#8:
      # private_key_file: /etc/mcp2cli/ci-reporting.pem   # or private_key_env: REPORTING_PRIVATE_KEY
      # signing_alg: ES256                                # default: from the key (ES256/ES384/RS256/EdDSA)
      # token_endpoint_auth_method: client_secret_post    # default: chosen automatically
```

With a private key, the client authenticates with a signed assertion whose `iss` and `sub` are the `client_id` and whose `aud` is the authorization server's issuer; register the matching public key (or JWKS) with the server's operator. Generate a key with `openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out key.pem` (convert older `BEGIN EC PRIVATE KEY` files with `openssl pkcs8 -topk8 -nocrypt`).

#### Client ID Metadata Document

Host a JSON document at an HTTPS URL with a path; its `client_id` must equal that URL exactly:

```json
{
  "client_id": "https://example.com/mcp2cli/client.json",
  "client_name": "mcp2cli",
  "redirect_uris": ["http://127.0.0.1/callback"],
  "grant_types": ["authorization_code", "refresh_token"],
  "response_types": ["code"],
  "token_endpoint_auth_method": "none"
}
```

```yaml
auth:
  client_metadata_url: https://example.com/mcp2cli/client.json
```

`auth login` fetches the document, checks its `client_id`, and uses its loopback `redirect_uris` (when the document cannot be fetched from where the CLI runs — the authorization server fetches it independently — it falls back to `http://127.0.0.1:<port>/callback` and says so):

- a URI **without a port** (`http://127.0.0.1/callback`) is served on an ephemeral port — or `auth.redirect_port` — relying on the loopback "any port" rule (RFC 8252 §7.3) that Client ID Metadata Document servers apply;
- a URI **with a port** (`http://127.0.0.1:33418/callback`) is served on exactly that port and sent verbatim, for servers that match redirect URIs exactly.

Only `http` loopback URIs (`127.0.0.1`, `[::1]`, `localhost`) are usable by a CLI; the document must list at least one.

#### Dynamic Client Registration

Registers a public native client (`application_type: "native"`, `grant_types: ["authorization_code", "refresh_token"]`, `token_endpoint_auth_method: "none"`). The registration is stored in the token file under the issuer and reused by later logins; a different issuer always gets its own registration. If the registered loopback port is busy, or the server rejects the stored client (`invalid_client`), mcp2cli registers again.

### Scopes

The initial request uses the `scope` from the server's 401 challenge, else the Protected Resource Metadata `scopes_supported`, else no `scope` at all. On top of that, `auth login` keeps the scopes of the token it replaces, adds any `--scope` values, and adds `offline_access` when the authorization server lists it (so a refresh token can be issued — though one is never assumed).

### Fixed redirect port

```yaml
auth:
  redirect_port: 33418    # http://127.0.0.1:33418/callback instead of an ephemeral port
```

---

## Token Refresh

When the stored token has a refresh token:

- Before the first request, a token that is expired or within 60 seconds of its expiry is refreshed. Fresh tokens (or tokens without a known expiry) are used as-is — there is no refresh on every call.
- If the server answers `401` anyway, the token is refreshed once and the request retried.
- Refresh requests send the `resource` parameter; a response without a new refresh token keeps the old one.
- If the authorization server answers `invalid_grant`, the stored token is cleared (unless another process already refreshed it) and the command fails with "Run `email auth login` to sign in".

Without a refresh token, an expired token produces the same "run `auth login`" error on the first `401`.

---

## Step-Up Authorization

When the server answers `403` with `WWW-Authenticate: Bearer error="insufficient_scope", scope="…"`:

- **Interactive** (stdin and stderr are terminals, no `--non-interactive`): mcp2cli opens the browser to re-authorize with the union of the previously requested/granted scopes and the challenged scopes, stores the new token, and retries the request.
- **Otherwise**: the command fails with the exact command to run, e.g.

  ```text
  the MCP server requires additional scope(s) "files:write" for this operation (HTTP 403 insufficient_scope). Run `email auth login --scope "files:read files:write"` to re-authorize.
  ```

Re-authorization is attempted at most twice per process and once per request; if the server still answers `insufficient_scope`, the failure is reported as permanent.

---

## Token Storage

Tokens are persisted per-config at:

```text
~/.local/share/mcp2cli/instances/<name>/tokens.json
```

A [branded CLI](branded-cli.md) keeps them in its own data directory instead — `~/.local/share/<name>/instances/<name>/tokens.json` — so it never shares credentials with a user's mcp2cli setup.

The file is written atomically with `0600` permissions (owner read/write only). A browser-OAuth entry looks like:

```json
{
  "tokens": {
    "email": {
      "bearer_token": "eyJ…",
      "account": "oauth:https://auth.example.com",
      "updated_at": "2026-11-29T10:00:00Z",
      "refresh_token": "…",
      "expires_at": "2026-11-29T11:00:00Z",
      "scope": "mail:read offline_access",
      "requested_scope": "mail:read offline_access",
      "issuer": "https://auth.example.com",
      "token_endpoint": "https://auth.example.com/oauth/token",
      "client_id": "…",
      "resource": "https://mcp.example.com/email",
      "token_endpoint_auth_method": "none"
    }
  },
  "registrations": {
    "email": {
      "https://auth.example.com": { "client_id": "…", "redirect_uris": ["http://127.0.0.1:52344/callback"], "registered_at": "…" }
    }
  }
}
```

All OAuth fields are optional: token files written by older releases (only `bearer_token`, `account`, `updated_at`) still load, and piped bearer tokens are stored without them. `auth logout` removes the token but keeps DCR registrations (they identify the client, not the user); delete the `registrations` entry to force a fresh registration.

### Custom Token Path

Override the default location:

```yaml
auth:
  token_store_file: /secure/path/tokens.json
```

---

## Auth States

| State | Meaning |
|-------|---------|
| `unauthenticated` | No token stored |
| `active` | Token stored and being sent with requests |

Check the current state:

```bash
email auth status
# → Auth state: active

email --json auth status | jq '.data.auth_session.state'
# → "active"
```

For OAuth tokens, `auth status` also shows the issuer, granted scopes, expiry, and whether a refresh is possible (`.data.oauth` in JSON output).

---

## Transport Behavior

| Transport | Auth Support | How |
|-----------|-------------|-----|
| Streamable HTTP | ✅ | `Authorization: Bearer <token>` injected on every request; 401 → refresh/re-login hint; 403 `insufficient_scope` → step-up |
| Stdio | ❌ | Subprocess inherits environment; set env vars in config |
| Demo | ❌ | No auth needed |

The streamable-HTTP transport loads the stored token and attaches an
`Authorization: Bearer <token>` header to every request automatically — no
per-call flags needed. Both `http` and `https` endpoints are supported; HTTPS
connections use TLS via `rustls` with the `webpki` root certificates, so a
production endpoint like `https://mcp.example.com/email` works out of the box.

For stdio servers that need authentication, pass credentials via environment:

```yaml
server:
  transport: stdio
  stdio:
    command: my-server
    env:
      API_KEY: sk-abc123
```

---

## See Also

- [Configuration Reference](../reference/config-reference.md) — auth config fields
- [Elicitation & Sampling](elicitation-and-sampling.md) — interactive auth flows
