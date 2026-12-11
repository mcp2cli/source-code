# Configuration Reference

Complete reference for the mcp2cli YAML configuration schema.

---

## Config File Location

```text
~/.local/share/mcp2cli/configs/<name>.yaml
```

Override with: `MCP2CLI_CONFIG_DIR=/custom/path`

---

## Full Schema

```yaml
schema_version: 1                            # Required. Always 1.

app:
  profile: bridge                            # Application profile (only "bridge" currently)

server:
  display_name: "My MCP Server"              # Human-readable name for --help banners
  transport: streamable_http                 # streamable_http | stdio
  endpoint: "http://localhost:3001/mcp"      # Required for streamable_http transport
  protocol_version: auto                     # auto | 2026-07-28 | 2025-11-25
  accept_language: null                      # e.g. "de-CH, en;q=0.5" (2026-07-28 servers)
  headers:                                   # Extra HTTP request headers (streamable_http only)
    X-Tenant: acme
    X-Api-Key: ${ACME_API_KEY}               # ${VAR} / ${VAR:-default} from the environment
  stdio:
    command: "npx"                           # Subprocess command (required for stdio)
    args:                                    # Subprocess arguments
      - "@modelcontextprotocol/server-everything"
    cwd: "/path/to/working/dir"             # Optional working directory
    env:                                     # Optional environment variables
      API_KEY: "sk-abc123"
      NODE_ENV: "production"
  roots:                                     # Optional: exposed via roots/list
    - uri: "file:///home/user/project"
      name: "Project Root"

defaults:
  output: human                              # human | json | ndjson
  timeout_seconds: 120                       # Operation timeout (0 = no timeout)

logging:
  level: warn                                # trace | debug | info | warn | error
  format: pretty                             # pretty | json
  outputs:
    - kind: stderr                           # stderr | stdout | file
    # - kind: file
    #   path: /var/log/mcp2cli.log

auth:
  browser_open_command: "xdg-open"           # For OAuth browser flows (null = disabled)
  token_store_file: null                     # Custom token path (auto-derived if null)
  # clients:                                 # Pre-registered OAuth clients, keyed by AS issuer
  #   "https://auth.example.com":
  #     client_id: mcp2cli-acme
  #     client_secret_env: ACME_OAUTH_CLIENT_SECRET
  # client_metadata_url: https://example.com/mcp2cli/client.json   # Client ID Metadata Document
  # redirect_port: 33418                     # Fixed loopback callback port

events:
  enable_stdio_events: true                  # Human-readable events on stderr
  http_endpoint: null                        # HTTP webhook URL (POST JSON per event)
  local_socket_path: null                    # Unix socket path (NDJSON)
  sse_endpoint: null                         # SSE server bind address (host:port)
  command: null                              # Shell command per event

profile:                                     # Optional: customize CLI surface
  display_name: "My Custom CLI"
  aliases: {}                                # Rename commands
  hide: []                                   # Hide commands from help/ls
  groups: {}                                 # Custom command grouping
  flags: {}                                  # Rename flags per command
  resource_verb: get                         # Verb for resource reads

discovery:                                   # Optional: where the command list comes from
  auto: true                                 # Discover on demand when nothing is cached
  snapshot: null                             # Inventory snapshot, relative to this file
  ttl_seconds: null                          # Re-discover when the list is older than this
  server_ttl: true                           # Honor the server's ttlMs/cacheScope hints

branding:                                    # Optional: publish as a CLI under its own name
  name: "email"                              # Product name (data dir, OAuth client, clientInfo)
  about: "Send mail from your terminal"      # Help header
  version: "1.4.0"                           # What --version prints
  after_help: null                           # Text after the top-level help
  builtin_commands: [auth]                   # Built-ins to expose (omit = all, [] = none)
  attribution: false                         # Append "— powered by mcp2cli" to the header
```

---

## Field Reference

### `schema_version`

| Type | Default | Required |
|------|---------|----------|
| `integer` | `1` | Yes |

Must be `1`. Used for future config migrations.

---

### `app`

#### `app.profile`

| Type | Default | Required |
|------|---------|----------|
| `string` | `"bridge"` | Yes |

The application profile to use. Currently only `bridge` is supported.

---

### `server`

#### `server.display_name`

| Type | Default | Required |
|------|---------|----------|
| `string` | `"MCP Bridge Server"` | No |

Human-readable name shown in `--help` banners and JSON output.

#### `server.transport`

| Type | Default | Required |
|------|---------|----------|
| `string` | `streamable_http` | Yes |

Transport protocol. Values:

| Value | Description |
|-------|-------------|
| `streamable_http` | HTTP JSON-RPC with SSE streaming |
| `stdio` | Stdin/stdout with subprocess |

#### `server.protocol_version`

| Type | Default | Values |
|------|---------|--------|
| `string` | `auto` | `auto`, `2026-07-28`, `2025-11-25` |

Which MCP protocol revision to speak:

- `auto` *(default)* — probe with `server/discover` and use the stateless
  **2026-07-28** revision when the server supports it; fall back to the
  **2025-11-25** `initialize` handshake otherwise (the spec's
  backward-compatibility algorithm).
- `2026-07-28` — modern only. Requests carry per-request `_meta` metadata;
  never falls back to the handshake (fails fast against legacy servers).
- `2025-11-25` — legacy only. Skips the probe and goes straight to the
  `initialize` handshake (saves one round trip on servers you know are
  legacy).

#### `server.accept_language`

| Type | Default |
|------|---------|
| `string \| null` | `null` |

Preferred languages for server-generated text (tool descriptions, prompts,
error messages), in HTTP `Accept-Language` syntax — e.g. `de-CH, de;q=0.9,
en;q=0.5`. Sent to MCP 2026-07-28 servers on every request as
`_meta["io.modelcontextprotocol/acceptLanguage"]` (SEP-2792). mcp2cli never
derives it from your locale; leave it unset to send nothing. Servers that do
not support the convention ignore it.

#### `server.headers`

| Type | Default |
|------|---------|
| `map<string, string>` | `{}` |

Extra HTTP headers sent on every request to a Streamable HTTP server — API
keys for a gateway, tenant ids, routing hints such as JetBrains IDEs'
`IJ_MCP_SERVER_PROJECT_PATH`. Values may reference the environment with
`${VAR}`, `${VAR:-default}` (and `$$` for a literal `$`), resolved when the
CLI connects; an unset `${VAR}` without a default is an error. A custom
`Authorization` header replaces OAuth for that server. `Content-Type`,
`Accept`, `Host`, `Last-Event-ID`, `Mcp-*` and hop-by-hop headers are
reserved. Override per run with `MCP2CLI_SERVER__HEADERS__<NAME>`. See
[Custom request headers](../features/transports.md#custom-request-headers).

#### `server.endpoint`

| Type | Default | Required |
|------|---------|----------|
| `string \| null` | `null` | For HTTP |

Full URL for the MCP server endpoint. Required when `transport: streamable_http`.

Special value: `https://demo.invalid/mcp` activates the built-in demo backend.

#### `server.stdio.command`

| Type | Default | Required |
|------|---------|----------|
| `string \| null` | `null` | For stdio |

Executable to spawn as the MCP server subprocess.

#### `server.stdio.args`

| Type | Default |
|------|---------|
| `string[]` | `[]` |

Arguments passed to the subprocess.

#### `server.stdio.cwd`

| Type | Default |
|------|---------|
| `string \| null` | `null` |

Working directory for the subprocess. If null, inherits the current directory.

#### `server.stdio.env`

| Type | Default |
|------|---------|
| `map<string, string>` | `{}` |

Environment variables merged into the subprocess environment.

#### `server.roots`

| Type | Default |
|------|---------|
| `array` | `[]` |

Roots exposed to the server via `roots/list`. Each entry has:

| Field | Type | Description |
|-------|------|-------------|
| `uri` | `string` | Root URI (typically `file://` paths) |
| `name` | `string` | Human-readable label |

---

### `defaults`

#### `defaults.output`

| Type | Default | Values |
|------|---------|--------|
| `string` | `human` | `human`, `json`, `ndjson` |

Default output format. Overridden by `--json` or `--output` flags.

#### `defaults.timeout_seconds`

| Type | Default | Range |
|------|---------|-------|
| `integer` | `120` | `0`–∞ |

Default timeout for all MCP operations, in seconds. `0` disables timeouts.

Overridden by `--timeout` flag per-command.

---

### `logging`

#### `logging.level`

| Type | Default | Values |
|------|---------|--------|
| `string` | `warn` | `trace`, `debug`, `info`, `warn`, `error` |

Minimum log level for tracing output.

#### `logging.format`

| Type | Default | Values |
|------|---------|--------|
| `string` | `pretty` | `pretty`, `json` |

Log output format. `json` is useful for log aggregation.

#### `logging.outputs`

| Type | Default |
|------|---------|
| `array` | `[{kind: stderr}]` |

Log output destinations. Each entry:

| Field | Values | Description |
|-------|--------|-------------|
| `kind` | `stderr`, `stdout`, `file` | Output target |
| `path` | (file only) | File path for `kind: file` |

---

### `auth`

#### `auth.browser_open_command`

| Type | Default |
|------|---------|
| `string \| null` | `null` |

Command to open URLs in the browser (for OAuth flows). Examples: `xdg-open`, `open`, `wsl-open`.

#### `auth.token_store_file`

| Type | Default |
|------|---------|
| `string \| null` | `null` (auto-derived) |

Custom path for token storage. If null, defaults to `instances/<name>/tokens.json`.

#### `auth.clients`

| Type | Default |
|------|---------|
| `map<issuer, client>` | `{}` |

Pre-registered OAuth clients, keyed by the authorization server's issuer identifier exactly as it appears in its metadata (e.g. `https://auth.example.com` — no trailing slash unless the issuer has one). Used before any other registration mechanism, and only for that issuer. Each entry:

| Field | Type | Meaning |
|-------|------|---------|
| `client_id` | `string` (required) | The registered client id |
| `client_secret` | `string \| null` | Secret for confidential clients (prefer `client_secret_env`) |
| `client_secret_env` | `string \| null` | Environment variable holding the secret; mutually exclusive with `client_secret` |
| `redirect_uri` | `string \| null` | The loopback redirect URI registered for the client (`http://127.0.0.1:<port>/<path>`; omit the port to accept any). Default `http://127.0.0.1:<ephemeral>/callback` |

```yaml
auth:
  clients:
    "https://auth.example.com":
      client_id: mcp2cli-acme
      client_secret_env: ACME_OAUTH_CLIENT_SECRET
```

#### `auth.client_metadata_url`

| Type | Default |
|------|---------|
| `string \| null` | `null` |

HTTPS URL (with a path, no fragment) of a [Client ID Metadata Document](../features/authentication.md#client-id-metadata-document) describing this CLI. Used as the `client_id` when the authorization server advertises `client_id_metadata_document_supported` and no `auth.clients` entry matches. The document must list at least one loopback `redirect_uris` entry.

#### `auth.redirect_port`

| Type | Default |
|------|---------|
| `integer \| null` | `null` (ephemeral port) |

Fixed port for the loopback OAuth redirect URI (`http://127.0.0.1:<port>/callback`), for authorization servers that match redirect URIs exactly.

---

### `events`

#### `events.enable_stdio_events`

| Type | Default |
|------|---------|
| `boolean` | `true` |

Write human-readable event lines to stderr.

#### `events.http_endpoint`

| Type | Default |
|------|---------|
| `string \| null` | `null` |

HTTP URL for webhook event delivery. Each event is POSTed as JSON.

#### `events.local_socket_path`

| Type | Default |
|------|---------|
| `string \| null` | `null` |

Path to a Unix domain socket for NDJSON event delivery.

#### `events.sse_endpoint`

| Type | Default |
|------|---------|
| `string \| null` | `null` |

Bind address for an SSE (Server-Sent Events) HTTP server. Format: `host:port`.

#### `events.command`

| Type | Default |
|------|---------|
| `string \| null` | `null` |

Shell command executed per event. Environment variables available:

| Variable | Content |
|----------|---------|
| `MCP_EVENT_TYPE` | Event type name |
| `MCP_EVENT_JSON` | Full JSON event |
| `MCP_EVENT_APP_ID` | Config name |
| `MCP_EVENT_MESSAGE` | One-line message |

---

### `profile`

Optional profile overlay for CLI customization.

#### `profile.display_name`

| Type | Default |
|------|---------|
| `string \| null` | `null` |

Custom name for `--help` banner. If null, uses `server.display_name`.

#### `profile.aliases`

| Type | Default |
|------|---------|
| `map<string, string>` | `{}` |

Command renames. Keys are original names (dot-notation for grouped), values are new names.

```yaml
aliases:
  long-running-operation: lro         # Top-level rename
  create.payload: object              # Grouped subcommand rename
```

#### `profile.hide`

| Type | Default |
|------|---------|
| `string[]` | `[]` |

Commands to hide from `--help` and `ls`.

#### `profile.groups`

| Type | Default |
|------|---------|
| `map<string, string[]>` | `{}` |

Custom grouping. Keys are group names, values are lists of command names.

```yaml
groups:
  mail:
    - send
    - reply
    - draft-create
```

#### `profile.flags`

| Type | Default |
|------|---------|
| `map<string, map<string, string>>` | `{}` |

Per-command flag renames. Outer key is command name, inner map is original→new.

```yaml
flags:
  echo:
    message: msg
```

#### `profile.resource_verb`

| Type | Default |
|------|---------|
| `string` | `"get"` |

Verb for the resource read command.

---

### `discovery`

Where the dynamic CLI gets its command list. See [Branded CLI → discovery](../features/branded-cli.md#discovery) for how the three sources are reconciled.

#### `discovery.auto`

| Type | Default |
|------|---------|
| `boolean` | `true` |

Discover the server's capabilities on demand when no tools are cached, so the first command ever run against a config already works. Built-in commands (`auth`, `jobs`, …) never trigger it. The discovery is time-boxed — 10 seconds on the way to `--help`, 30 on the way to a command, or `--timeout` if given — rather than subject to `defaults.timeout_seconds` per request. Set to `false` to restore the explicit workflow, where `ls` or `tool list` populates the cache.

#### `discovery.snapshot`

| Type | Default |
|------|---------|
| `string` (path) | `null` |

Path to an inventory snapshot written by `mcp2cli package snapshot`, relative to the config file. It seeds the cache whenever it is newer than what is cached, which gives a published CLI instant, offline `--help` — also before login.

#### `discovery.ttl_seconds`

| Type | Default |
|------|---------|
| `integer` | `null` (never) |

Before running a command, re-discover if the cached command list is older than this many seconds. If the refresh fails, the stale list is kept and nothing is reported. `--help` never triggers a refresh. When set, this overrides the server's own cache hints (`discovery.server_ttl`).

#### `discovery.server_ttl`

| Type | Default |
|------|---------|
| `boolean` | `true` |

Honor the freshness hints MCP 2026-07-28 servers attach to list results
(`ttlMs`, `cacheScope`; SEP-2549) when `ttl_seconds` is not set. Before a
command runs, a cached list whose server TTL has passed is re-fetched (a
server answering `ttlMs: 0` is therefore re-listed before every command), and
a list marked `private` is never reused after the credential changes (for
example after `auth login` as a different user). A failed refresh keeps the
stale list. Set to `false` to keep the cached list until `ls` refreshes it.

---

### `branding`

Identity of a CLI published on top of mcp2cli. The presence of this section switches the runtime into **embedded mode**: own help header and version, only the listed built-in commands, own OAuth client name and MCP `clientInfo`, own data directory, and mcp2cli's usage telemetry off unless `telemetry.enabled: true` is set explicitly. Full description: [Branded CLI](../features/branded-cli.md).

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `name` | `string` | invoked name | Product name. Names the data directory; shown on the OAuth consent screen and sent as MCP `clientInfo.name` |
| `about` | `string` | `server.display_name` | One-line description at the top of `--help` |
| `version` | `string` | mcp2cli's version | Printed by `--version`; sent as `clientInfo.version` |
| `after_help` | `string` | `null` | Free text after the top-level help |
| `builtin_commands` | `list` | all | Allowlist from `auth`, `jobs`, `doctor`, `inspect`, `ls`, `ping`, `log`, `complete`, `subscribe`, `unsubscribe`, `tool`, `resource`, `prompt`. `[]` exposes none |
| `attribution` | `boolean` | `false` | Append ` — powered by mcp2cli` to the help header |

---

## Environment Variable Overrides

Any config field can be overridden via environment variable:

```text
MCP2CLI_<PATH__TO__FIELD>=<value>
```

| Config Path | Environment Variable |
|-------------|---------------------|
| `logging.level` | `MCP2CLI_LOGGING__LEVEL` |
| `server.endpoint` | `MCP2CLI_SERVER__ENDPOINT` |
| `defaults.output` | `MCP2CLI_DEFAULTS__OUTPUT` |
| `defaults.timeout_seconds` | `MCP2CLI_DEFAULTS__TIMEOUT_SECONDS` |

Additionally:

| Variable | Description |
|----------|-------------|
| `MCP2CLI_CONFIG_DIR` | Override config directory path |
| `MCP2CLI_DATA_DIR` | Override data directory path |
| `MCP2CLI_CONFIG` | Path of the config file to load, instead of looking one up by name |
| `MCP2CLI_INVOKED_AS` | Command name to run as, instead of the one in `argv[0]`. With `MCP2CLI_CONFIG`, this is how a [launcher](../features/branded-cli.md#writing-your-own-launcher) starts a published CLI without a symlink |

---

## Data Directories

| Path | Content |
|------|---------|
| `configs/` | Named config YAML files |
| `instances/<name>/discovery.json` | Cached discovery inventory |
| `instances/<name>/tokens.json` | Stored auth credentials |
| `instances/<name>/session.json` | Negotiated capabilities cache |
| `instances/<name>/daemon.json` | Daemon PID file |
| `instances/<name>/daemon.sock` | Daemon Unix socket |
| `instances/<name>/jobs/` | Background job records |
| `active.json` | Currently active config pointer |

Default base: `~/.local/share/mcp2cli/`

A config with a [`branding`](#branding) section uses `~/.local/share/<branding.name>/` instead (`~/Library/Application Support/<name>/` on macOS), so a published CLI never shares state — in particular, tokens — with the user's own mcp2cli setup. With `MCP2CLI_DATA_DIR` set it uses `$MCP2CLI_DATA_DIR/apps/<branding.name>/`.

---

## Minimal Configs

### HTTP server

```yaml
schema_version: 1
server:
  transport: streamable_http
  endpoint: http://localhost:3001/mcp
```

### Stdio server

```yaml
schema_version: 1
server:
  transport: stdio
  stdio:
    command: npx
    args: ['@modelcontextprotocol/server-everything']
```

### Demo mode

```yaml
schema_version: 1
server:
  transport: streamable_http
  endpoint: https://demo.invalid/mcp
```

---

## `telemetry`

Anonymous usage telemetry configuration. See [Telemetry Collection Guide](../telemetry-collection.md) for full details.

| Field | Type | Default | Description |
|-------|------|---------|-------------|
| `enabled` | `bool` | `true` | Master switch. Set to `false` to disable telemetry |
| `endpoint` | `string?` | `null` | Optional HTTP endpoint for shipping NDJSON event batches |
| `batch_size` | `int` | `25` | Number of events to batch before shipping to HTTP endpoint |

```yaml
telemetry:
  enabled: true
  # endpoint: "https://your-collector.example.com/v1/events"
  # batch_size: 25
```

### Disabling telemetry

Any one of these disables telemetry completely:

```yaml
# In config
telemetry:
  enabled: false
```

```bash
# Via environment
export MCP2CLI_TELEMETRY=off

# Via CLI flag
mcp2cli --no-telemetry ls

# Via DO_NOT_TRACK standard
export DO_NOT_TRACK=1
```

---

## See Also

- [CLI Reference](cli-reference.md) — every command and flag
- [Getting Started](../getting-started.md) — config setup walkthrough
- [Profile Overlays](../features/profile-overlays.md) — profile customization guide
- [Telemetry Collection](../telemetry-collection.md) — telemetry backend setup
