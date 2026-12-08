# MCP Extensions: Skills, Events, and Watch

MCP servers can declare official **extensions** in their capabilities — in
`server/discover` on MCP 2026-07-28, or in the `initialize` result on 2025-11-25.
mcp2cli ships built-in commands for the ones a command line can use:

| Command | Extension | What it does |
|---|---|---|
| `skills …` | Skills (`io.modelcontextprotocol/skills`, SEP-2640) | Browse, verify and download [Agent Skills](https://agentskills.io) a server publishes |
| `events …` | Events (`io.modelcontextprotocol/events`, SEP-3415) | Poll, stream, or webhook-subscribe to server events |
| `watch` | core `subscriptions/listen` | Keep a notification stream open (list changes, resource updates, task status) |

`skills` and the request-style `events` commands work with either revision; `watch`
and `events stream` hold a stream open and need an MCP 2026-07-28 server. mcp2cli
only calls an extension's methods after the server declares it; otherwise the
command explains what is missing. The
[Tasks extension](background-jobs.md) is covered separately.

---

## Skills

```bash
email skills list                                  # name, description, file count/size, URI
email skills show refunds                          # frontmatter + file manifest with digests
email skills read refunds                          # print SKILL.md
email skills read refunds --file references/GUIDE.md
email skills pull refunds --out ./skills           # write every file, verified
email skills ls-dir skill://acme/billing/refunds   # resources/directory/read (if the server supports it)
```

A skill can be addressed by its **name** (as listed) or by the **URI of its `SKILL.md`**.
If two skills on the same server share a name, mcp2cli lists the candidates and asks
for the URI instead of picking one.

**Integrity.** Skills are instructions an agent will act on, so mcp2cli treats their
content strictly:

- Every file is checked against the manifest's `size` and SHA-256 `digest`. A mismatch
  — corrupted, tampered with, or changed since the manifest was fetched — refuses the
  content (`refusing unverified content`).
- A `SKILL.md`'s YAML frontmatter must equal the frontmatter the server published for
  the skill.
- Only files listed in the manifest can be read; `--file` paths resolve against the
  skill's root and may not escape it.
- Skills above the extension's guaranteed limits (512 files, 16 MiB) are declined with
  an explanation.
- Skills whose content is generated (`resources: "dynamic"`) carry no digests;
  `pull` requires `--allow-dynamic` for them.

`skills pull` writes to `<out>/<config-name>/<scheme>/<path>`, so the same skill URI
from two different servers never lands in the same place and the origin is always
visible in the path.

---

## Events

```bash
email events list                                         # event types and delivery modes
email events poll email.received --arg from='*@acme.com'  # one poll; prints the next cursor
email events poll email.received --cursor c41 --watch     # keep polling, NDJSON per event
email events stream incident.created --arg severity=P1    # push stream (events/stream)
email events subscribe incident.created \
  --callback-url https://hooks.example.com/mcp --ttl-ms 3600000   # webhook
email events unsubscribe incident.created --callback-url https://hooks.example.com/mcp
```

Subscription arguments come from repeatable `--arg KEY=VALUE` (values parse as JSON
when valid, e.g. `--arg limit=10`) or one `--args-json '{…}'` object.

**Poll.** Without `--watch` one poll runs and the result (events plus the next
`cursor`) is printed. With `--watch`, polling continues at the server's `nextPollMs`
(never faster than `--min-interval-ms`, default 1000), backlogs flagged `hasMore`
drain immediately, and each event is printed as one JSON line — pipe it into `jq`.
Persist the last cursor yourself if you need to resume later.

**Stream.** `events stream` opens a long-lived `events/stream` request and prints each
`notifications/events/event` as NDJSON until you press Ctrl+C, the server terminates
the stream, or `--limit N` events have arrived. On exit it prints the last cursor to
resume from. No request timeout applies to the stream — the server's heartbeats are
the liveness signal.

**Webhook.** `events subscribe` registers an HTTPS callback. If you omit `--secret`,
mcp2cli generates a [Standard Webhooks](https://www.standardwebhooks.com/) secret
(`whsec_…`) and prints it: configure your receiver with it and pass it again with
`--secret` when you refresh the subscription before its `refreshBefore` time.
`--no-expiry` asks for a subscription that never lapses.

Event types whose `x-mcp-header` annotations are invalid are excluded from
`events list`, as the extension requires. Over Streamable HTTP, annotated arguments
are mirrored into `Mcp-Param-*` headers.

---

## Watch

MCP 2026-07-28 removed the always-open notification channel: notifications flow only
while a `subscriptions/listen` request stays open. `subscribe <URI>` verifies a
subscription and releases it; `watch` keeps it open:

```bash
email watch                          # tool, resource and prompt list changes
email watch --resource mail://inbox  # notifications/resources/updated for one URI
email watch --task task-42           # task status changes (Tasks extension)
email watch --events                 # event type list changes (Events extension)
email watch --tools --limit 1        # exit after the first change
```

Each notification is printed as one JSON line (`{"method": …, "params": …}`), starting
with the server's `notifications/subscriptions/acknowledged`, which shows the filter
it agreed to honor. List-changed notifications also mark the cached command list
stale.

---

## Limitations

- `watch` and `events stream` need a direct connection to the server; they do not
  stream through a running `mcp2cli daemon`.
- MCP Apps (`io.modelcontextprotocol/ui`) is not supported: a terminal cannot host the
  sandboxed HTML views, so servers fall back to plain results.

See [Protocol Coverage](../protocol-coverage.md#extensions-skills-events-and-others) for
the full matrix.
