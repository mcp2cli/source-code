# Upgrading

Behavior changes worth knowing about when moving between mcp2cli releases.

## 0.2.6 → 0.2.7

- Custom HTTP request headers for Streamable HTTP servers: `server.headers`
  in a config (values may use `${VAR}` / `${VAR:-default}`),
  `MCP2CLI_SERVER__HEADERS__<NAME>` per run, `--header` with `--url`, and
  `config init --header`. See
  [Custom request headers](features/transports.md#custom-request-headers).
  Existing configs are unaffected.

## 0.2.4 → 0.2.6

- OAuth `client_credentials` (machine-to-machine) clients: a pre-registered
  client with `grant_type: client_credentials` gets tokens without a browser,
  including under `--non-interactive`, authenticating with a client secret or
  `private_key_jwt`. Existing configs are unaffected.
- `mcp2cli <name> …` against a config that exists but fails to load (0.2.5)
  now reports the load error instead of "config '<name>' was not found".

## 0.2.3 → 0.2.4

0.2.4 is checked against the official MCP conformance suite (see
[Protocol coverage](protocol-coverage.md#conformance)); fixing what it found
changes a few behaviors:

- `auth login` refuses a server whose protected-resource metadata names a
  `resource` that does not cover the MCP endpoint (another origin, or an
  unrelated path), as RFC 9728 requires. It used to request a token for
  whatever resource the metadata named.
- `auth login` probes for the server's `WWW-Authenticate` challenge with an MCP
  `POST` instead of a `GET`, so servers that only serve `POST` now hand over
  their metadata location and scopes.
- On MCP 2025-11-25 Streamable HTTP servers, server requests (elicitation,
  sampling, roots) are now answered — previously they went unanswered until
  the server timed out — and every request is accompanied by a `GET` for the
  server's standalone event stream, which servers without one answer `405`.
- `skills` and the request-style `events` commands also work on 2025-11-25
  servers that declare the extension in `initialize`.

## 0.1.x → 0.2.0

0.2.0 tracks the **final** MCP 2026-07-28 revision (0.1.6–0.1.10 implemented its
May 2026 release candidate), adds the Skills and Events extensions, and implements
MCP 2026-07-28 authorization. Most of it is additive; these changes can be noticed:

**Discovery and caching**

- Lists are now read across every `nextCursor` page. Servers with large catalogs
  expose more commands than before.
- Resource discovery also calls `resources/templates/list`, so parameterised
  resources appear as typed commands for servers that never embedded templates in
  `resources/list`.
- On MCP 2026-07-28 servers the cached command list now honors the server's
  `ttlMs` / `cacheScope` hints: a stale list is re-fetched before a command runs,
  and a `private` list is not reused under a different credential. A server that
  answers `ttlMs: 0` is therefore re-listed before every command. Set
  `discovery.server_ttl: false` to keep the old "cache until `ls`" behavior, or
  `discovery.ttl_seconds` to choose your own lifetime.

**Authorization** (see [Authentication](features/authentication.md))

- Without a `scope` in the server's 401 challenge or `scopes_supported` in its
  protected-resource metadata, `auth login` no longer falls back to the
  authorization server's own `scopes_supported`, as the spec requires.
- Dynamic client registrations are stored per authorization server and reused;
  `auth logout` removes the token but keeps the registration.
- Every HTTP 401 ends with an explicit "run `auth login`" message, after one
  refresh attempt when a refresh token is stored.

**Command surface**

- New built-in commands `watch`, `skills` and `events`. A [branded CLI](features/branded-cli.md)
  that does not set `branding.builtin_commands` exposes them too; list the
  built-ins you want explicitly to keep the previous surface.
- On MCP 2026-07-28 sessions, server-initiated requests that are not part of an
  `input_required` result are rejected (`-32602`) instead of being shown as prompts.

**Files**

- Generated configs (`config init`, `package init`) are written by a different
  YAML serializer: some string values are now quoted (`version: "1.4.0"`) and
  sequences are indented differently. Both forms load identically.
- Timestamps in state and token files are written as RFC 3339 `…Z` (previously
  sometimes `+00:00`). Existing files are read unchanged.
