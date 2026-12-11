# Transports

mcp2cli supports three transport modes for connecting to MCP servers. Each transport handles the JSON-RPC communication layer differently.

---

## Overview

```mermaid
graph TB
    subgraph "mcp2cli"
        ENGINE["Protocol Engine"]
    end

    ENGINE -->|"JSON-RPC over HTTP"| HTTP["Streamable HTTP<br/>Remote servers"]
    ENGINE -->|"JSON-RPC over stdin/stdout"| STDIO["Stdio<br/>Local subprocesses"]
    ENGINE -->|"File-backed state"| DEMO["Demo<br/>Offline testing"]
```

| Transport | Config Value | When to Use |
|-----------|-------------|-------------|
| **Streamable HTTP** | `streamable_http` | Remote servers, production, shared infrastructure |
| **Stdio** | `stdio` | Local development, testing, subprocess servers |
| **Demo** | `streamable_http` + `demo.invalid` endpoint | Learning, offline testing, CI fixtures |

---

## Streamable HTTP

Connects to a remote MCP server over HTTP with JSON-RPC request/response cycles and SSE (Server-Sent Events) for streaming. Both `http` (handy for local development) and `https` (TLS via rustls, required for real or authenticated servers) endpoints are supported.

### Configuration

```yaml
server:
  transport: streamable_http
  endpoint: http://127.0.0.1:3001/mcp     # plain HTTP for local/dev
```

For a real or authenticated server, use an `https` endpoint so the connection is encrypted with TLS (rustls):

```yaml
server:
  transport: streamable_http
  endpoint: https://mcp.example.com/email  # TLS via rustls
```

### How It Works

Behavior depends on the negotiated MCP protocol revision (see
[Protocol version selection](#protocol-version-selection)):

**MCP 2026-07-28 (stateless):**

1. **Era probe:** POSTs `server/discover`; a `DiscoverResult` selects the stateless revision
2. **No sessions:** the `Mcp-Session-Id` header is never sent
3. **Request metadata headers:** every POST carries `MCP-Protocol-Version`, `Mcp-Method`, and (for `tools/call` / `resources/read` / `prompts/get`) `Mcp-Name`; values outside the header-safe ASCII range use the spec's `=?base64?…?=` encoding
4. **Custom param headers:** tool parameters annotated with `x-mcp-header` in the input schema are mirrored as `Mcp-Param-*` headers; tools with invalid annotations are excluded from discovery
5. **SSE responses:** the server may stream request-scoped notifications followed by the final response
6. **Server input requests:** delivered as `resultType: "input_required"` results (MRTR) and resolved by retrying the request — never as server-initiated JSON-RPC requests
7. **Change notifications:** delivered on a `subscriptions/listen` POST response stream
8. **Cancellation:** closing the response stream cancels the request

**MCP 2025-11-25 (legacy):**

1. **Initialization:** sends `initialize` request with client capabilities
2. **Session negotiation:** server may return a session ID via `Mcp-Session-Id` header
3. **Operations:** each MCP operation is a POST with JSON-RPC body
4. **SSE responses:** the server can stream responses as SSE events
5. **Notifications:** server notifications arrive via the SSE stream

### Protocol version selection

By default (`server.protocol_version: auto`) mcp2cli probes with
`server/discover` and falls back to the 2025-11-25 `initialize` handshake
when the server does not answer with a recognised modern response — the
exact backward-compatibility algorithm from the 2026-07-28 spec. Pin a
revision to skip detection:

```yaml
server:
  transport: streamable_http
  endpoint: https://mcp.example.com/email
  protocol_version: "2026-07-28"   # or "2025-11-25", or auto (default)
```

### Custom request headers

Some servers need extra headers on every request: a gateway API key, a tenant
id, or a routing hint. Set them under `server.headers`:

```yaml
server:
  transport: streamable_http
  endpoint: https://mcp.example.com/mcp
  headers:
    X-Tenant: acme
    X-Api-Key: ${ACME_API_KEY}            # read from the environment
    X-Region: ${ACME_REGION:-eu-west-1}   # with a fallback
```

- **Environment references** are resolved each time the CLI connects:
  `${VAR}` (an error naming `VAR` when it is unset), `${VAR:-default}` (the
  default when unset or empty), and `$$` for a literal `$`. Keep secrets in
  the environment rather than in the file.
- **Per run:** `MCP2CLI_SERVER__HEADERS__<NAME>=<value>` adds or replaces a
  header for one invocation. Environment names cannot contain `-`, so this
  suits names like `IJ_MCP_SERVER_PROJECT_PATH`; for dashed names, reference
  a variable from the config instead (`X-Tenant: ${TENANT}`).
- **Ad hoc:** `mcp2cli --url <URL> --header 'Name: value' …` (repeatable;
  `Name=value` works too).
- **At creation:** `mcp2cli config init … --header 'Name: value'` stores the
  header in the new config. Quote `${…}` in single quotes so your shell keeps
  it for mcp2cli to resolve later.
- **`Authorization`** may be set. It is then the credential: mcp2cli sends no
  OAuth bearer token and does not start a login when the server answers
  `401`. Use it for static API keys (`Authorization: Bearer ${API_TOKEN}`).
- Headers mcp2cli manages for the protocol cannot be overridden:
  `Content-Type`, `Accept`, `Content-Length`, `Host`, `Last-Event-ID`, any
  `Mcp-*` header, and hop-by-hop headers. Header names are case-insensitive.
- Headers are sent on every request to the MCP endpoint, including the
  unauthenticated probe that starts an OAuth login. They are never sent to
  authorization servers. They are ignored for stdio servers (use
  `server.stdio.env`).
- A running [daemon](daemon-mode.md) resolves `${VAR}` once, when it starts.

#### Example: JetBrains IDEs with several projects open

The MCP server built into IntelliJ IDEA and other JetBrains IDEs serves every
open project. The `IJ_MCP_SERVER_PROJECT_PATH` header selects which one a
request is for. Copy the Streamable HTTP URL from *Settings → Tools → MCP
Server*, then either pin a config per project:

```bash
mcp2cli config init --name idea-api --endpoint <URL from the IDE> \
  --header 'IJ_MCP_SERVER_PROJECT_PATH: /home/me/src/api'
```

or let one config follow the directory you run it in:

```bash
mcp2cli config init --name idea --endpoint <URL from the IDE> \
  --header 'IJ_MCP_SERVER_PROJECT_PATH: ${PWD}'
cd ~/src/web && idea ls        # targets the "web" project
```

Override it for a single run with
`MCP2CLI_SERVER__HEADERS__IJ_MCP_SERVER_PROJECT_PATH=/path idea ls`.

### Authentication

Add an `Authorization` header automatically via `auth login`:

```bash
email auth login
# Prompted for token → stored in instances/<name>/tokens.json
# All subsequent requests include the Authorization header
```

### Running a Test Server

```bash
npx @modelcontextprotocol/server-everything streamableHttp
# Listening on http://127.0.0.1:3001/mcp
```

### Custom CA certificates (`SSL_CERT_FILE`)

By default, HTTPS connections trust the bundled Mozilla root set
(`webpki-roots`) — no system trust store is needed. In corporate
environments that run a TLS-inspection proxy (mitmproxy, ZScaler,
Cloudflare WARP, Fortinet, …), outbound HTTPS traffic is re-signed with a
private root CA that isn't in that bundle, and connections fail with:

```text
Error: streamable HTTP request failed: client error (Connect)
```

Set `SSL_CERT_FILE` to a PEM file containing the extra CA certificate(s)
to trust — the same convention curl, Python `requests`, Go's `net/http`,
and Ruby's OpenSSL bindings use:

```bash
export SSL_CERT_FILE=/opt/corp/mitmproxy-ca-cert.pem
email ls
```

The bundled roots are never removed — `SSL_CERT_FILE` only adds to the
trust store, and unsetting it restores the default behavior exactly. This
applies to every outbound HTTPS connection mcp2cli makes: the MCP
transport, telemetry shipping, and OAuth login. An unset or unreadable
`SSL_CERT_FILE` degrades to the bundled roots with a warning rather than
failing outright.

---

## Stdio

Spawns a local subprocess and communicates via line-delimited JSON-RPC over stdin/stdout.

### Configuration

```yaml
server:
  transport: stdio
  stdio:
    command: npx
    args: ['@modelcontextprotocol/server-everything']
    cwd: /path/to/project           # Optional working directory
    env:                             # Optional environment variables
      API_KEY: sk-abc123
      NODE_ENV: development
```

### How It Works

1. **Spawn:** mcp2cli starts the subprocess with the given command/args
2. **Initialize:** Sends JSON-RPC `initialize` over stdin
3. **Operations:** Writes JSON-RPC requests to stdin, reads responses from stdout
4. **Notifications:** Server notifications arrive on stdout between responses
5. **Shutdown:** Sends stdin EOF when done; subprocess exits

### Key Behaviors

- **Process lifetime:** The subprocess lives for the duration of the CLI command. Use [Daemon Mode](daemon-mode.md) to keep it alive.
- **stderr passthrough:** The subprocess stderr is inherited for debugging (server log messages appear in terminal)
- **Environment variables:** The `env` map is merged with the current environment

### Running a Test Server

```bash
# This is what mcp2cli spawns internally:
npx @modelcontextprotocol/server-everything
```

---

## Demo Mode

A file-backed backend that simulates an MCP server without network or subprocess. Ideal for learning and testing.

### Configuration

```yaml
server:
  transport: streamable_http
  endpoint: https://demo.invalid/mcp    # Magic demo endpoint
```

### How It Works

When the endpoint is `demo.invalid`, mcp2cli activates the demo backend:

- **Discovery:** Returns a static set of tools, resources, and prompts
- **Tool calls:** Echo back arguments with mock responses
- **State:** Persisted to `~/.local/share/mcp2cli/demo-remote-state.json`
- **No network:** Everything runs locally in-process

### Use Cases

- Learning mcp2cli without setting up a real server
- CI/CD tests that need deterministic MCP behavior
- Documentation examples

```bash
mcp2cli config init --name demo --app bridge \
  --transport streamable_http --endpoint https://demo.invalid/mcp

mcp2cli use demo
mcp2cli ls          # Shows demo capabilities
mcp2cli echo --message "hello"
```

---

## Ad-Hoc Transport Selection

Skip config files entirely with `--url` or `--stdio`:

```bash
# HTTP — creates ephemeral streamable_http config
mcp2cli --url http://127.0.0.1:3001/mcp ls

# Stdio — creates ephemeral stdio config
mcp2cli --stdio "npx @modelcontextprotocol/server-everything" ls

# Stdio with environment
mcp2cli --stdio "python server.py" --env API_KEY=secret echo --message test
```

See [Ad-Hoc Connections](ad-hoc-connections.md) for full details.

---

## Transport Comparison

| Feature | Streamable HTTP | Stdio | Demo |
|---------|----------------|-------|------|
| Remote servers | ✅ | ❌ | ❌ |
| Local subprocess | ❌ | ✅ | ❌ |
| Offline operation | ❌ | ❌ | ✅ |
| Session persistence | Via Mcp-Session-Id | Process lifetime | File-backed |
| Auth support | ✅ Bearer tokens | ❌ | ❌ |
| SSE streaming | ✅ | N/A | N/A |
| Daemon compatible | ✅ | ✅ | ✅ |
| Startup latency | Network RTT | Process spawn | ~0ms |

---

## See Also

- [Ad-Hoc Connections](ad-hoc-connections.md) — `--url` and `--stdio` without config
- [Daemon Mode](daemon-mode.md) — keep connections warm
- [Configuration Reference](../reference/config-reference.md) — full server config options
