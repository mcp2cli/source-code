# Protocol Coverage

**mcp2cli** implements two revisions of the [Model Context Protocol](https://modelcontextprotocol.io/) end-to-end:

- **[MCP 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25)** — the *legacy* (session-oriented) revision: `initialize` handshake, `Mcp-Session-Id` on HTTP, server-initiated JSON-RPC requests.
- **[MCP 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28)** — the *modern* (stateless) revision, stable since 2026-07-28: no handshake, per-request `_meta` metadata, `server/discover`, Multi Round-Trip Requests (MRTR), `subscriptions/listen`, cache hints, and tasks as an official extension. mcp2cli tracks the **final** revision (not the May 2026 release candidate) — see [RC → final changes](#rc--final-changes).

On top of the core revision, mcp2cli implements the official **Tasks**, **Skills** and **Events** extensions, and every client-affecting SEP that is Final or Accepted — see the [SEP coverage matrix](#sep-coverage-matrix).

Conformance is checked against the **official MCP conformance suite** on every CI run: mcp2cli passes the full client requirement sets of both revisions — see [Conformance](#conformance).

This page is the canonical reference for **what is supported in each revision, how it surfaces on the CLI, and where the implementation lives in source**.

- [Protocol versions & negotiation](#protocol-versions--negotiation)
- [Lifecycle](#lifecycle)
- [Discovery](#discovery)
- [Tool invocation](#tool-invocation)
- [Resources](#resources)
- [Prompts](#prompts)
- [Completions](#completions)
- [Server-initiated interactions](#server-initiated-interactions)
  - [Multi Round-Trip Requests (2026-07-28)](#multi-round-trip-requests-2026-07-28)
  - [Elicitation](#elicitation)
  - [Sampling](#sampling)
  - [Roots](#roots)
- [Notifications](#notifications)
  - [Progress](#progress)
  - [Logging](#logging)
  - [Cancellation](#cancellation)
  - [List-changed](#list-changed)
  - [Resource updates](#resource-updates)
- [Tasks (long-running operations)](#tasks-long-running-operations)
- [Extensions: Skills, Events, and others](#extensions-skills-events-and-others)
- [Request metadata: trace context and language](#request-metadata-trace-context-and-language)
- [Transports](#transports)
- [RC → final changes](#rc--final-changes)
- [SEP coverage matrix](#sep-coverage-matrix)
- [Conformance](#conformance)
- [Known gaps](#known-gaps)

---

## Protocol versions & negotiation

MCP 2026-07-28 removed the negotiation handshake: every request carries its
protocol version, client identity, and client capabilities in `_meta`
(`io.modelcontextprotocol/protocolVersion`, `…/clientInfo`,
`…/clientCapabilities`), and every modern server implements the
`server/discover` RPC ([SEP-2575](https://github.com/modelcontextprotocol/modelcontextprotocol/pull/2575)).

mcp2cli follows the spec's backward-compatibility algorithm out of the box
(`server.protocol_version: auto`, the default):

1. Before the first real operation, probe with `server/discover`
   (advertising `2026-07-28`).
2. A `DiscoverResult` → the server is **modern**: pick a mutually supported
   version, cache the advertised capabilities/identity, and speak
   statelessly from then on.
3. A recognised modern JSON-RPC error (`UnsupportedProtocolVersionError`
   `-32022`, `HeaderMismatch` `-32020`, `MissingRequiredClientCapability`
   `-32021`) → the server is modern but rejected the version: retry with a
   version from its advertised `supported` list, or report the mismatch.
4. Anything else — a plain `-32601`, an implementation-defined error, an
   HTTP `4xx` without a modern error body, or silence within the probe
   timeout (stdio) → the server is **legacy**: fall back to the
   `2025-11-25` `initialize` handshake.

Pin the behavior per config when you don't want auto-detection:

```yaml
server:
  protocol_version: "2026-07-28"   # modern only — never falls back
  # protocol_version: "2025-11-25" # legacy only — skips the probe
  # protocol_version: auto         # default
```

```bash
mcp2cli config init --name email --transport streamable-http \
  --endpoint https://mcp.example.com/email --protocol-version 2026-07-28
```

`doctor` and `inspect` report the negotiated revision and era:

```text
protocol: 2026-07-28 (stateless, per-request _meta)
protocol: 2025-11-25 (initialize handshake)
```

**Source.** [`src/mcp/protocol.rs`](../src/mcp/protocol.rs) — `VersionPolicy`, `ProtocolEra`, `probe_request`, `classify_probe_response`, `select_modern_version`, `inject_modern_meta`. Per-transport bootstrap: [`src/mcp/client.rs`](../src/mcp/client.rs) — `ensure_ready` on both `StdioMcpClient` and `StreamableHttpMcpClient`.

---

## Lifecycle

| Method / notification | Direction | 2025-11-25 | 2026-07-28 |
|---|---|---|---|
| `initialize` | client → server | **Supported** — sent on first request of every session | *Removed by spec* — replaced by per-request `_meta` |
| `notifications/initialized` | client → server | **Supported** | *Removed by spec* |
| `server/discover` | client → server | — | **Supported** — era probe, capability discovery, liveness |
| `ping` | bidirectional | **Supported** — `mcp2cli ping` | *Removed by spec* — `ping` transparently maps to `server/discover` |

**What mcp2cli does.** Against legacy servers, every transport runs the `initialize` handshake through [`ProtocolEngine`](../src/mcp/protocol.rs) and advertises client capabilities (elicitation, sampling, roots). Against modern servers, the `server/discover` probe replaces the handshake at the same round-trip cost, and each request carries the required `_meta` fields — including `extensions: { "io.modelcontextprotocol/tasks": {} }` so servers may return task handles. Negotiated capabilities are cached in the state store and inspected by `doctor` / `inspect`.

**CLI surface.**

```bash
email ping                # legacy: MCP ping; modern: server/discover round-trip
email doctor              # health + negotiated protocol revision and era
email inspect             # full capability dump for the active config
```

**Source.** [`src/mcp/protocol.rs`](../src/mcp/protocol.rs) — `initialize_request`, `complete_initialize`, `probe_request`, `complete_discover`.

---

## Discovery

| Method / notification | Direction | 2025-11-25 | 2026-07-28 |
|---|---|---|---|
| `tools/list` | client → server | **Supported** | **Supported** |
| `resources/list` | client → server | **Supported** | **Supported** |
| `resources/templates/list` | client → server | **Supported** | **Supported** |
| `prompts/list` | client → server | **Supported** | **Supported** |
| `notifications/*/list_changed` | server → client | **Supported** — invalidates cache | Delivered via [`subscriptions/listen`](#resource-updates) only — `watch` holds the stream open |
| `nextCursor` pagination | both | **Supported** — every page followed | **Supported** — every page followed |
| `ttlMs` / `cacheScope` on list results | server → client | — | **Honored** — drive cache expiry (SEP-2549) |

**What mcp2cli does.** `ls` issues the four `*/list` requests and persists the merged inventory to the state store as a [`DiscoveryInventoryView`]. Subsequent commands read from the cache rather than re-querying on every invocation. On legacy servers, inbound `list_changed` notifications write a stale marker file; the next `ls` refreshes the cache.

- **Pagination.** Every list follows `nextCursor` until the server stops returning one. Cursors are opaque — an empty string is a valid cursor, only an absent/`null` `nextCursor` ends the list. A repeated cursor or more than 100 pages stops the walk with a warning instead of looping.
- **Resource templates.** Resource discovery also calls `resources/templates/list`, so parameterised resources become typed commands even when a server does not embed templates in `resources/list`.
- **Cache hints (SEP-2549).** On modern servers the `ttlMs`/`cacheScope` of every page are merged (shortest TTL wins, any `private` page makes the list private) and stored per category. Before running a command, a list whose TTL has passed — or a `private` list fetched with a different credential — is re-fetched; if that refresh fails the stale list is still served, as the spec allows. Absent or negative `ttlMs` means "immediately stale". An explicit `discovery.ttl_seconds` overrides the server's hints, and `discovery.server_ttl: false` turns them off.

On MCP 2026-07-28 over Streamable HTTP, tools whose `x-mcp-header` annotations are invalid (SEP-2243) are **excluded from discovery** with a logged warning, as the spec requires.

The cache is what powers the **dynamic CLI** — [`apps::dynamic::build_dynamic_cli`](../src/apps/dynamic.rs) reads a [`CommandManifest`](../src/apps/manifest.rs) built from the inventory and materialises a `clap` tree where every tool / resource template / prompt becomes a subcommand with flags.

**CLI surface.**

```bash
email ls                         # populate / refresh the cache
email ls --tools                 # filter by primitive
```

**Source.** [`src/mcp/protocol.rs`](../src/mcp/protocol.rs) — `discover_method_name`, `CacheHints`. Pagination: [`src/mcp/client.rs`](../src/mcp/client.rs) — `perform_paginated`. Cache and freshness: [`src/runtime/state.rs`](../src/runtime/state.rs) — `CategoryFreshness`; [`src/apps/inventory.rs`](../src/apps/inventory.rs). Header-annotation validation: [`src/mcp/client.rs`](../src/mcp/client.rs) — `reject_invalid_header_tools`.

---

## Tool invocation

| Method | Direction | 2025-11-25 | 2026-07-28 |
|---|---|---|---|
| `tools/call` | client → server | **Supported** — progress token + optional `_meta.task` | **Supported** — progress token; MRTR retries; task results via the tasks extension |
| `x-mcp-header` param mirroring (HTTP) | client → server | — | **Supported** — annotated params become `Mcp-Param-*` headers |

**What mcp2cli does.** Each discovered tool becomes a clap subcommand with flags derived from its JSON Schema input. Type coercion handles strings, numbers, booleans, enums, arrays, and nested objects; complex shapes fall back to a `--config <JSON>` escape hatch. `--background` elevates the call to a [task](#tasks-long-running-operations): on legacy servers via `_meta.task`, on modern servers by advertising the tasks extension and accepting a `resultType: "task"` handle.

Modern results carry a required `resultType` field; mcp2cli treats results without it as `"complete"` (as the spec requires of clients) and resolves `"input_required"` results through [MRTR](#multi-round-trip-requests-2026-07-28) automatically.

**CLI surface.**

```bash
# Dynamic (typed flags per tool):
email send --to user@example.com --body "Meeting at 3"
email search --query "metrics" --limit 10

# Static/protocol-shaped (any server, opaque args):
mcp2cli invoke send --arg to=user@example.com --arg body=@body.txt
mcp2cli invoke slow-job --background          # returns job id; see `jobs`
```

**Source.** Request mapping: [`src/mcp/protocol.rs`](../src/mcp/protocol.rs) — `map_operation_to_request` / `map_operation_to_modern_request`. Header mirroring: [`src/mcp/client.rs`](../src/mcp/client.rs) — `extract_param_headers`, `encode_header_value`.

---

## Resources

| Method / notification | Direction | 2025-11-25 | 2026-07-28 |
|---|---|---|---|
| `resources/read` | client → server | **Supported** | **Supported** (MRTR-capable) |
| `resources/subscribe` | client → server | **Supported** | *Removed by spec* — replaced by `subscriptions/listen` |
| `resources/unsubscribe` | client → server | **Supported** | *Removed by spec* — closing the listen stream unsubscribes |
| `subscriptions/listen` | client → server | — | **Supported** — see below |
| `notifications/resources/updated` | server → client | **Supported** | **Supported** — on the listen stream, tagged with `subscriptionId` |

**What mcp2cli does.** Concrete resources read with `get <URI>`; parameterised resource templates (e.g. `file:///{path}`) surface as typed commands whose flags fill the template parameters.

Subscriptions differ per revision:

- **2025-11-25** — `subscribe <URI>` sends `resources/subscribe`; updates flow through the event broker to stderr, webhooks, Unix sockets, or SSE endpoints, depending on [event sink configuration](features/event-system.md).
- **2026-07-28** — subscriptions last only while a `subscriptions/listen` stream stays open. `subscribe <URI>` opens the stream with `notifications.resourceSubscriptions: [<URI>]`, waits for `notifications/subscriptions/acknowledged`, reports it, and releases the stream (which is the protocol's cancellation signal). `unsubscribe` resolves locally — there is nothing to send. To *keep* receiving updates, `watch --resource <URI>` holds the stream open and prints each `notifications/resources/updated` as NDJSON (also `--tools`, `--prompts`, `--resources`, `--task <id>`, `--events`).

**CLI surface.**

```bash
email get mail://inbox                          # read a concrete URI
email get "file:///{path}" --path docs/index.md # parameterised template
email subscribe mail://inbox                    # legacy: resources/subscribe; modern: listen + ack
email unsubscribe mail://inbox                  # modern: local no-op with explanation
```

**Source.** [`src/mcp/protocol.rs`](../src/mcp/protocol.rs) — subscribe mappings. Listen streams: [`src/mcp/client.rs`](../src/mcp/client.rs) — `modern_subscribe` on both transports. Update handling: [`src/mcp/handler.rs`](../src/mcp/handler.rs).

---

## Prompts

| Method | Direction | 2025-11-25 | 2026-07-28 |
|---|---|---|---|
| `prompts/get` | client → server | **Supported** | **Supported** (MRTR-capable) |

**What mcp2cli does.** Each prompt becomes a subcommand. Typed flags are derived from the prompt's declared arguments; dotted argument names (e.g. `context.thread_id`) nest under `--context-thread-id` by default, with overlay support for renaming.

**CLI surface.**

```bash
email prompt review-diff --diff-file hunk.patch
email prompt summarise --context-thread-id 123
```

**Source.** [`src/mcp/protocol.rs`](../src/mcp/protocol.rs) — `flatten_prompt_arguments`.

---

## Completions

| Method | Direction | 2025-11-25 | 2026-07-28 |
|---|---|---|---|
| `completion/complete` | client → server | **Supported** — with `ref.context` | **Supported** |

**What mcp2cli does.** `complete` asks the server for suggested values for a reference point (a resource URI template variable or a prompt argument). The `ref.context` object lets the server answer context-sensitively (for example, completing only files inside a previously chosen directory).

**CLI surface.**

```bash
mcp2cli complete \
  --ref-type prompt \
  --ref-name summarise \
  --arg-name context.thread_id \
  --value 12
```

**Source.** [`src/mcp/model.rs`](../src/mcp/model.rs) — `McpOperation::Complete`. [`src/mcp/protocol.rs`](../src/mcp/protocol.rs) — `completion_params`.

---

## Server-initiated interactions

MCP is bidirectional, but the mechanics changed between revisions:

- **2025-11-25** — servers send their own JSON-RPC requests
  (`elicitation/create`, `sampling/createMessage`, `roots/list`) on the
  active stream; the client answers inline (on Streamable HTTP, by
  `POST`ing the response). Requests not tied to a client request arrive on
  the standalone `GET` stream, which mcp2cli keeps open while a request
  runs.
- **2026-07-28** — servers **must not** send requests. They return an
  `InputRequiredResult` (`resultType: "input_required"`) whose
  `inputRequests` map embeds the same request shapes; the client gathers
  the answers and **retries the original request** with `inputResponses`.
  This is the Multi Round-Trip Requests pattern
  ([SEP-2322](https://github.com/modelcontextprotocol/modelcontextprotocol/pull/2322)).

Either way, the same terminal-first handlers answer the requests, so the
user experience is identical across revisions.

A server request that arrives *outside* an MRTR result on a 2026-07-28
session (for example a stray `elicitation/create` written to stdout) is
not associated with any client request (SEP-2260). mcp2cli never prompts
the user for it and answers `-32602`.

### Multi Round-Trip Requests (2026-07-28)

| Piece | mcp2cli |
|---|---|
| `resultType: "input_required"` on `tools/call` / `resources/read` / `prompts/get` | **Supported** — resolved automatically |
| `inputRequests` (elicitation / sampling / roots entries) | **Supported** — dispatched through the standard handlers |
| `requestState` opaque echo | **Supported** — echoed verbatim, never inspected; omitted when absent |
| Fresh JSON-RPC id per retry | **Supported** |
| Round-trip guard | Capped at 8 rounds per logical operation |

**Source.** [`src/mcp/protocol.rs`](../src/mcp/protocol.rs) — `parse_input_required`, `attach_input_responses`. [`src/mcp/handler.rs`](../src/mcp/handler.rs) — `fulfill_input_requests`. Driver: [`src/mcp/client.rs`](../src/mcp/client.rs) — `drive_modern_operation`.

### Elicitation

| Method | Direction | 2025-11-25 | 2026-07-28 |
|---|---|---|---|
| `elicitation/create` | server → client | **Supported** — form + URL modes | **Supported** — embedded in MRTR `inputRequests` |
| `notifications/elicitation/complete` | server → client | **Supported** | *Removed by spec* (the retry carries the outcome) |
| URL-mode `elicitationId` | server → client | Used for correlation | *Removed by spec* — servers correlate through `requestState`; not required |

Servers request structured input from the user mid-operation — e.g. a destructive action that wants confirmation or a missing parameter. mcp2cli renders:

- **Form mode** — a terminal prompt per field from the JSON Schema, with type validation.
- **URL mode** — prints a URL and waits for the user to complete the flow out-of-band, then continues.

See [`docs/features/elicitation-and-sampling.md`](features/elicitation-and-sampling.md).

**Source.** [`src/mcp/handler.rs`](../src/mcp/handler.rs) — `handle_elicitation_request`.

### Sampling

| Method | Direction | 2025-11-25 | 2026-07-28 |
|---|---|---|---|
| `sampling/createMessage` | server → client | **Supported** | **Supported** — embedded in MRTR `inputRequests`; feature deprecated by SEP-2577 but fully functional |

Servers ask the client to run an LLM completion on their behalf. mcp2cli always keeps the human in the loop: the inbound request is displayed with the tool context and pending message, and the user approves, edits, or rejects before the reply is forwarded.

> MCP 2026-07-28 deprecates the Sampling feature (12-month removal window,
> [SEP-2577](https://github.com/modelcontextprotocol/modelcontextprotocol/pull/2577)).
> mcp2cli keeps answering sampling requests for as long as servers send them.

See [`docs/features/elicitation-and-sampling.md`](features/elicitation-and-sampling.md).

**Source.** [`src/mcp/handler.rs`](../src/mcp/handler.rs) — `handle_sampling_request`.

### Roots

| Method / notification | Direction | 2025-11-25 | 2026-07-28 |
|---|---|---|---|
| `roots/list` | server → client | **Supported** | **Supported** — embedded in MRTR `inputRequests`; feature deprecated by SEP-2577 |
| `notifications/roots/list_changed` | client → server | **Supported** | *Removed by spec* |

The client advertises a list of filesystem or URI roots that scope where a server may read/write. Configure roots in the app config ([`roots` section](reference/config-reference.md)); they are returned on demand.

**Source.** [`src/mcp/handler.rs`](../src/mcp/handler.rs) — `handle_roots_list`.

---

## Notifications

### Progress

| Notification | Direction | 2025-11-25 | 2026-07-28 |
|---|---|---|---|
| `notifications/progress` | server → client | **Supported** | **Supported** — on the originating request's response stream |

Every long-running request (`tools/call`, `resources/read`, `prompts/get`, task operations) is stamped with a unique `_meta.progressToken`. Incoming progress notifications are correlated back to the operation and emitted as `RuntimeEvent::Progress` — rendered on stderr for human users, streamed as NDJSON to configured event sinks for programmatic consumers.

**Source.** Token injection: [`src/mcp/protocol.rs`](../src/mcp/protocol.rs) — `inject_progress_token`. Notification routing: [`src/mcp/handler.rs`](../src/mcp/handler.rs) — `handle_progress`.

### Logging

| Method / notification | Direction | 2025-11-25 | 2026-07-28 |
|---|---|---|---|
| `logging/setLevel` | client → server | **Supported** | *Removed by spec* — level travels per-request in `_meta` |
| `_meta["io.modelcontextprotocol/logLevel"]` | client → server | — | **Supported** — injected on every request once set |
| `notifications/message` | server → client | **Supported** | **Supported** — only for requests that asked for logs |

The `log <LEVEL>` command works in both revisions: on legacy servers it sends `logging/setLevel`; on modern servers it persists the level in the state store, and every subsequent request carries it in `_meta["io.modelcontextprotocol/logLevel"]`. Server logs are surfaced as `RuntimeEvent::ServerLog` on the configured sinks either way.

> MCP 2026-07-28 deprecates the Logging feature (SEP-2577); log to stderr
> (stdio) or OpenTelemetry per the suggested migration.

**CLI surface.**

```bash
email log debug     # ask the server for debug-level logs
email log warning   # back off
```

**Source.** [`src/mcp/protocol.rs`](../src/mcp/protocol.rs) — `modern_offline_result`, `META_LOG_LEVEL`. Persistence: [`src/runtime/state.rs`](../src/runtime/state.rs) — `set_server_log_level`.

### Cancellation

| Mechanism | Direction | 2025-11-25 | 2026-07-28 |
|---|---|---|---|
| `notifications/cancelled` | bidirectional | **Supported** | **Supported** on stdio (client → server; server → client only to end a `subscriptions/listen` / `events/stream` stream) |
| Closing the response stream (HTTP) | client → server | — | **Supported** — the transport-level disconnect is the cancel signal; no notification is sent over HTTP |

Pressing Ctrl+C during a pending request sends `notifications/cancelled` (stdio) or closes the response stream (modern HTTP — the client sends no notifications over HTTP in 2026-07-28). Incoming cancels are accepted and surfaced as a runtime event; no state is corrupted if a cancel arrives after the response.

**Source.** [`src/mcp/handler.rs`](../src/mcp/handler.rs), [`src/mcp/client.rs`](../src/mcp/client.rs) — `cancel_request`.

### List-changed

| Notification | Direction | 2025-11-25 | 2026-07-28 |
|---|---|---|---|
| `notifications/tools/list_changed` | server → client | **Supported** — writes stale marker | Opt-in via `subscriptions/listen` (`toolsListChanged`) |
| `notifications/resources/list_changed` | server → client | **Supported** — writes stale marker | Opt-in via `subscriptions/listen` (`resourcesListChanged`) |
| `notifications/prompts/list_changed` | server → client | **Supported** — writes stale marker | Opt-in via `subscriptions/listen` (`promptsListChanged`) |

On legacy servers these arrive on any active stream and invalidate the discovery cache. On modern servers they only flow on an open `subscriptions/listen` stream; one-shot CLI invocations rely on the `ttlMs` freshness hints and explicit `ls` refreshes instead.

**Source.** [`src/mcp/handler.rs`](../src/mcp/handler.rs) — `handle_list_changed`.

### Resource updates

| Notification | Direction | 2025-11-25 | 2026-07-28 |
|---|---|---|---|
| `notifications/resources/updated` | server → client | **Supported** | **Supported** — on the listen stream, tagged with `io.modelcontextprotocol/subscriptionId` |

Emitted as a `RuntimeEvent` for every configured sink. On stdio, modern notifications are demultiplexed by the `subscriptionId` `_meta` field, as the spec requires.

**Source.** [`src/mcp/handler.rs`](../src/mcp/handler.rs) — `handle_resource_updated`.

---

## Tasks (long-running operations)

| Method / field | Direction | 2025-11-25 (experimental core) | 2026-07-28 (`io.modelcontextprotocol/tasks` extension) |
|---|---|---|---|
| Opt-in | client → server | `_meta.task` per request (via `--background`) | Extension advertised in `clientCapabilities.extensions`; server decides per request |
| Task creation | server → client | `_meta.task` on the result | `CreateTaskResult` (`resultType: "task"`) — may arrive unsolicited |
| `tasks/get` | client → server | **Supported** | **Supported** — polled with the server's `pollIntervalMs`; terminal states carry `result`/`error` |
| `tasks/result` | client → server | **Supported** (blocking) | *Removed by spec* — mapped to `tasks/get` |
| `tasks/update` | client → server | — | **Supported** — answers `input_required` task states |
| `tasks/cancel` | client → server | **Supported** | **Supported** (cooperative) |
| `notifications/tasks` | server → client | `notifications/tasks/status` | **Supported** — full `DetailedTask`; `watch --task <id>` subscribes via `taskIds` |
| `Mcp-Name` routing header | client → server | — | **Supported** — `params.taskId` on `tasks/get|update|cancel` |
| `tasks/list` | client → server | not used | *Removed by spec* |

**What mcp2cli does.** Passing `--background` on an invocation returns immediately with a job id; mcp2cli persists a [`JobRecord`](../src/runtime/state.rs) and later invocations use `jobs` to poll, wait, cancel, or stream updates — even across separate process invocations because the record lives on disk.

On modern servers the extension is server-directed: if a server returns a task handle for a call that was **not** `--background`, mcp2cli polls it to completion transparently and returns the final result as if the call had been synchronous — including answering `input_required` states (elicitations embedded in the task) via `tasks/update`.

**CLI surface.**

```bash
email send --to team@example.com --background
# returns: { "job_id": "...", "remote_task_id": "...", "status": "pending" }

email jobs show <job-id>
email jobs wait <job-id> --timeout 300
email jobs watch <job-id>            # stream progress events
email jobs cancel <job-id>
```

See [`docs/features/background-jobs.md`](features/background-jobs.md).

**Source.** [`src/mcp/protocol.rs`](../src/mcp/protocol.rs) — `parse_modern_task`, `TASKS_EXTENSION_ID`. Polling driver: [`src/mcp/client.rs`](../src/mcp/client.rs) — `poll_modern_task`, `finish_modern_task`. Job persistence: [`src/runtime/state.rs`](../src/runtime/state.rs).

---

## Extensions: Skills, Events, and others

Extensions are negotiated through `capabilities.extensions`: mcp2cli
declares the ones it implements per request (`io.modelcontextprotocol/tasks`,
`io.modelcontextprotocol/events`) and only calls an extension's methods after
the server declares it — in `server/discover` on 2026-07-28, or in its
`initialize` capabilities on 2025-11-25 (the official conformance suite
serves Skills that way). Request-style commands work on either revision;
the long-lived streams (`watch`, `events stream`) need 2026-07-28. See [`docs/features/mcp-extensions.md`](features/mcp-extensions.md)
for usage.

| Extension | Identifier | mcp2cli |
|---|---|---|
| Tasks (SEP-2663) | `io.modelcontextprotocol/tasks` | **Supported** — see [Tasks](#tasks-long-running-operations) |
| Skills (SEP-2640) | `io.modelcontextprotocol/skills` | **Supported** — `skills list`, `show`, `read`, `pull`, `ls-dir` |
| Events (SEP-3415) | `io.modelcontextprotocol/events` | **Supported** — `events list`, `poll`, `stream`, `subscribe`, `unsubscribe`; `watch --events` |
| OAuth client credentials (SEP-1046) | `io.modelcontextprotocol/oauth-client-credentials` | Supported: `grant_type: client_credentials` with `client_secret_basic` / `client_secret_post` or `private_key_jwt` (see [Authentication](features/authentication.md#machine-to-machine-client-credentials)) |
| Enterprise-managed authorization (SEP-990) | `io.modelcontextprotocol/enterprise-managed-authorization` | Not implemented |
| MCP Apps (SEP-1865) | `io.modelcontextprotocol/ui` | Not declared — a terminal cannot host the sandboxed HTML views; servers fall back to text |
| Server Cards (SEP-2127) | — (static document) | Not used — mcp2cli connects to a configured endpoint |

**Skills.** Every file fetched for a skill is checked against the manifest's
`size` and SHA-256 `digest`, and a `SKILL.md`'s YAML frontmatter must equal the
entry's `frontmatter`; any mismatch refuses the content. Only files listed in the
held manifest are read, relative references resolve against the skill root,
skills over the 512-file / 16 MiB limits are declined with an explanation,
`"dynamic"` skills need `--allow-dynamic`, duplicate names are never resolved
silently, and `pull` writes under `<out>/<config>/…` so the originating server
is always recoverable from the path. `resources/directory/read` is only called
when the server declares `directoryRead: true`.

**Events.** All three delivery modes are covered: `events poll` (single poll,
or `--watch` honouring `nextPollMs`, draining `hasMore` immediately, with a
1000 ms floor), `events stream` (a long-lived `events/stream`, events printed as
NDJSON; `notifications/events/active|error|terminated|heartbeat` handled), and
webhooks (`events subscribe|unsubscribe`, with a generated Standard Webhooks
`whsec_` secret). Event types whose `x-mcp-header` annotations are invalid are
excluded from `events list`; annotated arguments are mirrored as `Mcp-Param-*`
headers and `Mcp-Name` carries the event name. The Events error codes
(`-32023`…`-32027`) are explained in error messages.

**Source.** [`src/apps/extensions.rs`](../src/apps/extensions.rs). Streams: [`src/mcp/client.rs`](../src/mcp/client.rs) — `McpClient::stream_request`.

---

## Request metadata: trace context and language

| `_meta` key | SEP | mcp2cli |
|---|---|---|
| `traceparent`, `tracestate`, `baggage` | SEP-414 (Final) | **Supported** — copied from the `TRACEPARENT` / `TRACESTATE` / `BAGGAGE` environment variables (the OpenTelemetry env carrier) into every request, both eras; malformed values are dropped |
| `io.modelcontextprotocol/acceptLanguage` | SEP-2792 (Accepted) | **Supported** — set `server.accept_language` (Accept-Language syntax); never inferred from the locale |
| `io.modelcontextprotocol/logLevel` | SEP-2575 | **Supported** — see [Logging](#logging) |

A CLI run inside a traced pipeline (CI job, agent harness) therefore joins the caller's trace without extra flags:

```bash
TRACEPARENT=00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01 email send --to …
```

**Source.** [`src/mcp/protocol.rs`](../src/mcp/protocol.rs) — `trace_context_from_env`, `ProtocolEngine::with_accept_language`.

---

## Transports

mcp2cli speaks four transports, all behind the single [`McpClient`](../src/mcp/client.rs) trait. Transport selection comes from the active config (`server.transport`) or CLI flags (`--url`, `--stdio`).

| Transport | Source | When to use |
|---|---|---|
| **Stdio** | [`StdioMcpClient`](../src/mcp/client.rs) | Local MCP server packaged as a command (`npx @modelcontextprotocol/server-everything`, Python packages, custom binaries) |
| **Streamable HTTP** | [`StreamableHttpMcpClient`](../src/mcp/client.rs) | Remote or local-networked servers. JSON-RPC POST + Server-Sent Events on the response body |
| **Daemon IPC** | [`DaemonMcpClient`](../src/mcp/client.rs) | Automatic when `mcp2cli daemon` is running for the active config — reuses a warm connection instead of paying init cost every call |
| **VSOCK / Unix shim** | [`vsock_shim`](../src/mcp/vsock_shim.rs) | `mcp-<server>-<tool>` symlinks dialing a host-side bridge; AF_VSOCK in production, AF_UNIX for dev/CI |

Streamable HTTP behavior per revision:

| Aspect | 2025-11-25 | 2026-07-28 |
|---|---|---|
| Sessions | `Mcp-Session-Id` header honoured | *Removed* — never sent |
| Request metadata headers | `MCP-Protocol-Version` after init | `MCP-Protocol-Version`, `Mcp-Method`, `Mcp-Name` on every POST (base64 sentinel encoding for unsafe values) |
| Custom param headers | — | `x-mcp-header`-annotated tool params mirrored as `Mcp-Param-*`; invalid annotations exclude the tool from discovery |
| Server-initiated messages | JSON-RPC requests on SSE streams, answered by `POST`ing the response; response streams are read incrementally | *Removed* — MRTR interim results instead |
| Long-lived notifications | Standalone `GET` stream, opened alongside each request (a `405` just means the server has none) | `subscriptions/listen` POST response stream |
| SSE resumability (`Last-Event-ID`, SEP-1699) | **Supported** — a response stream that closes before its answer is resumed with `GET` + `Last-Event-ID` after the server's `retry` interval (default 1 s), up to 5 times | *Removed* — broken streams are re-issued as new requests |
| Protocol errors | HTTP status only | HTTP `4xx` **with** JSON-RPC error bodies (`-32020`…`-32022`) surfaced as JSON-RPC errors; on `HeaderMismatch` the tool definition is re-read and the call retried once |
| Long-lived streams | — | `subscriptions/listen` (`watch`) and `events/stream` read incrementally; SSE comment keep-alives ignored |

The demo backend (`--url demo.invalid/mcp`) is a file-backed client used for offline onboarding and tests; it is not a real MCP transport.

See [`docs/features/transports.md`](features/transports.md) and [`docs/features/daemon-mode.md`](features/daemon-mode.md) for operator docs.

---

## RC → final changes

mcp2cli first implemented 2026-07-28 against the May 2026 release candidate. The final revision changed several wire details; all are handled:

| Change in the final revision | mcp2cli |
|---|---|
| Error codes renumbered: `HeaderMismatch` -32020, `MissingRequiredClientCapability` -32021, `UnsupportedProtocolVersion` -32022 | Uses the final codes; the pre-RC `-32004` is still recognised during era detection |
| `DiscoverResult.serverInfo` removed — identity moves to result `_meta["io.modelcontextprotocol/serverInfo"]` | Read from `_meta`; RC-era top-level field still accepted |
| `DiscoverResult` is a `CacheableResult` (`ttlMs`, `cacheScope`) | Parsed |
| `clientInfo` optional (SHOULD) | Always sent |
| `subscriptions/listen` has a graceful-close result; servers end stdio streams with `notifications/cancelled` | Both handled |
| `notifications/elicitation/complete` and URL-mode `elicitationId` removed | Not required |
| `notifications/cancelled.requestId` required; clients send no notifications over HTTP | Enforced |
| JSON-RPC error responses may omit `id` | Accepted |
| SSE resumability (`Last-Event-ID`) removed | Never used |
| `resultType` is `"input_required"` (the RC blog said `"inputRequired"`) | Uses `"input_required"` |

---

## SEP coverage matrix

Client-affecting SEPs with status **Final** or **Accepted** (from the [SEP index](https://modelcontextprotocol.io/seps)). Process and governance SEPs are omitted.

| SEP | Title | Status | mcp2cli |
|---|---|---|---|
| 2575 | Make MCP stateless (`server/discover`, per-request `_meta`) | Final | Supported |
| 2567 | Sessionless MCP via explicit state handles | Final | Supported (no `Mcp-Session-Id` on modern servers) |
| 2322 | Multi Round-Trip Requests | Final | Supported |
| 2260 | Server requests must be associated with a client request | Final | Supported (unassociated requests rejected with -32602) |
| 2243 | HTTP header standardization (`Mcp-Method`, `Mcp-Name`, `Mcp-Param-*`) | Final | Supported, incl. extension methods and HeaderMismatch retry |
| 2549 | TTL / cache scope for list results | Final | Supported (drives cache expiry) |
| 2577 | Deprecate roots, sampling, logging | Final | Features kept working while deprecated |
| 2663 | Tasks extension | Final | Supported |
| 2164 | Resource-not-found is -32602 | Final | Supported (-32002 still understood) |
| 2106 | JSON Schema 2020-12 for tool schemas; any `structuredContent` | Final | Supported (schemas passed through) |
| 2133 | Extensions (`capabilities.extensions`) | Final | Supported |
| 414 | OpenTelemetry trace context in `_meta` | Final | Supported |
| 2640 | Skills extension | Final | Supported |
| 3415 | Events extension | Final | Supported |
| 2468 | `iss` in authorization responses | Final | Supported |
| 837 | `application_type` in dynamic client registration | Final | Supported (`native`) |
| 2352 | Credentials bound to the authorization server | Final | Supported |
| 2350 | Client-side scope accumulation on step-up | Final | Supported |
| 2351 | RFC 8414 well-known suffix | Final | Supported |
| 2207 | Refresh-token guidance | Final | Supported |
| 991 | Client ID Metadata Documents | Final | Supported (`auth.client_metadata_url`) |
| 985 | Protected Resource Metadata (RFC 9728) | Final | Supported |
| 835 | Default scopes and scope challenges | Final | Supported |
| 1036 | URL-mode elicitation | Final | Supported |
| 1330 / 1034 | Elicitation enum schemas and defaults | Final | Supported |
| 1577 | Sampling with tools | Final | Not declared (`sampling.tools` is not advertised; human-in-the-loop sampling only) |
| 1686 | Tasks (2025-11-25 experimental core) | Final | Supported on legacy servers |
| 973 / 986 | Icons, tool-name format | Final | Supported (passed through) |
| 1303 | Input validation errors as tool errors | Final | Server-side; `isError` results are shown as tool errors |
| 1699 | SSE polling via server disconnect | Final | Obsolete in 2026-07-28 (resumability removed) |
| 1046 | OAuth client credentials (extension) | Final | Supported |
| 990 | Enterprise-managed authorization (extension) | Final | Not implemented |
| 1865 | MCP Apps (extension) | Final | Not applicable to a terminal client |
| 2127 | Server Cards (extension) | Final | Not used |
| 2792 | Per-request language preference | Accepted | Supported (`server.accept_language`) |

---

## Conformance

The [official MCP conformance suite](https://github.com/modelcontextprotocol/conformance)
(`@modelcontextprotocol/conformance`, pinned in CI) starts a test server per
scenario and drives the real `mcp2cli` binary against it through
[`tests/conformance/client.py`](../tests/conformance/client.py), an adapter
that only chooses which CLI commands a user would run — every protocol
message comes from mcp2cli itself. CI runs, on every push and pull request:

| Run | Result |
|---|---|
| `--requirements 2025-11-25` (the revision's required client scenarios, on its stateful wire) | **All pass** |
| `--requirements 2026-07-28` (the revision's required client scenarios, on its stateless wire) | **All pass** |
| `--suite all` (every client scenario, including extensions and 2025-03-26 back-compat) | **All pass** except the four optional auth extensions listed in [`tests/conformance/expected-failures.yml`](../tests/conformance/expected-failures.yml) |

Covered along the way: the initialize handshake and stateless request
metadata; tool calls; elicitation defaults; SSE resumption; Multi Round-Trip
Requests; `Mcp-Method` / `Mcp-Name` / `Mcp-Param-*` headers and invalid
`x-mcp-header` tools; JSON Schema 2020-12 preservation without `$ref`
fetching; every authorization scenario (metadata discovery variants, CIMD,
DCR, pre-registration, scope selection and step-up, token endpoint auth
methods, resource validation, `offline_access`, authorization-server
migration, RFC 9207 `iss` checks, 2025-03-26 fallbacks); and the Skills
extension's no-prefetch, digest, size and frontmatter verification.

Run it locally: see [`tests/conformance/README.md`](../tests/conformance/README.md).

## Known gaps

- **Authorization (OAuth 2.1) flows.** `auth login` implements MCP 2026-07-28 authorization for streamable-HTTP servers (pre-registered clients, Client ID Metadata Documents, DCR, issuer-bound credentials, RFC 9207 `iss` checks, refresh tokens, and `insufficient_scope` step-up). Machine-to-machine clients use the `client_credentials` grant with a secret or `private_key_jwt`. See [`docs/features/authentication.md`](features/authentication.md) for the current matrix.
- **Multi-root `notifications/roots/list_changed` debouncing.** Clients may spam the server if root config is hot-reloaded in a tight loop; there is no built-in debounce window.
- **Long-lived streams.** `watch` and `events stream` need a direct connection; while `mcp2cli daemon` serves a config they report that instead of streaming through it. They send the current bearer token but do not run the 401 refresh / 403 step-up recovery that ordinary requests get. Trace context is read from the CLI's environment, so daemon-routed requests carry the daemon's (usually none).
- **Auth extensions.** The enterprise-managed authorization (SEP-990), DPoP and workload-identity (JWT bearer) extensions are not implemented. These are the only conformance scenarios mcp2cli fails; none is required by a specification revision.
- **MCP Apps.** `io.modelcontextprotocol/ui` is not declared, so servers fall back to plain tool results; app-only tools (`_meta.ui.visibility: ["app"]`) are still listed as ordinary commands.

Found a gap not listed here? File an issue — the intent is to track spec coverage accurately.
