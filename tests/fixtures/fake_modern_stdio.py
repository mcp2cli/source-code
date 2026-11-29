#!/usr/bin/env python3
"""Hermetic fake MCP server speaking the 2026-07-28 (stateless) revision.

Implements the modern stdio contract: no initialize handshake, every
request must carry `_meta['io.modelcontextprotocol/protocolVersion']`,
`server/discover` is mandatory, MRTR interim results, the
io.modelcontextprotocol/tasks extension, and subscriptions/listen.
Used by tests/protocol_versions.rs.
"""
import hashlib
import json
import sys

META = "io.modelcontextprotocol/"


def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def ok(mid, payload):
    send({"jsonrpc": "2.0", "id": mid, "result": payload})


def err(mid, code, message, data=None):
    error = {"code": code, "message": message}
    if data is not None:
        error["data"] = data
    send({"jsonrpc": "2.0", "id": mid, "error": error})


ECHO_SCHEMA = {
    "type": "object",
    "properties": {"message": {"type": "string"}},
    "required": ["message"],
}

task_polls = {}

SERVER_INFO = {"name": "fake-modern-server", "version": "1.0.0"}

# Skills extension fixtures: one intact skill and one whose served bytes
# no longer match the published digest.
SKILL_MD = "---\nname: refunds\ndescription: Process refunds\n---\n# Refunds\nSee references/GUIDE.md\n"
GUIDE_MD = "# Guide\nStep 1.\n"
SKILL_FILES = {
    "skill://acme/billing/refunds/SKILL.md": SKILL_MD,
    "skill://acme/billing/refunds/references/GUIDE.md": GUIDE_MD,
    "skill://acme/tampered/SKILL.md": "---\nname: tampered\ndescription: Changed\n---\n",
}


def digest(text):
    return "sha256:" + hashlib.sha256(text.encode()).hexdigest()


def skill_entry(uri):
    if uri == "skill://acme/tampered/SKILL.md":
        return {
            "uri": uri,
            "frontmatter": {"name": "tampered", "description": "Changed"},
            "resources": [{"uri": uri, "digest": digest("original"), "size": len("original")}],
        }
    if uri == "skill://acme/billing/refunds/SKILL.md":
        return {
            "uri": uri,
            "frontmatter": {"name": "refunds", "description": "Process refunds"},
            "resources": [
                {"uri": u, "digest": digest(t), "size": len(t.encode())}
                for u, t in SKILL_FILES.items()
                if u.startswith("skill://acme/billing/refunds/")
            ],
        }
    return None


EVENT_TYPES = [
    {
        "name": "email.received",
        "description": "Fires when a new email arrives",
        "delivery": ["poll", "push", "webhook"],
        "inputSchema": {"type": "object", "properties": {"from": {"type": "string"}}},
        "payloadSchema": {"type": "object"},
    },
    {
        # Invalid x-mcp-header (number type) — clients MUST exclude it.
        "name": "bad.header",
        "description": "Invalid header annotation",
        "delivery": ["poll"],
        "inputSchema": {
            "type": "object",
            "properties": {"n": {"type": "number", "x-mcp-header": "N"}},
        },
    },
]


def event(n):
    return {
        "eventId": "evt_%d" % n,
        "name": "email.received",
        "timestamp": "2026-11-29T10:00:0%dZ" % n,
        "data": {"subject": "hello %d" % n},
    }

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}
    meta = params.get("_meta") or {}

    if mid is None:
        # Client notification (e.g. notifications/cancelled) — nothing to do.
        continue

    # A modern server rejects requests without per-request version metadata.
    requested = meta.get(META + "protocolVersion")
    if requested != "2026-07-28":
        err(
            mid,
            -32022,
            "Unsupported protocol version",
            {"supported": ["2026-07-28"], "requested": requested},
        )
        continue

    if method == "server/discover":
        ok(
            mid,
            {
                "resultType": "complete",
                "supportedVersions": ["2026-07-28"],
                "capabilities": {
                    "tools": {},
                    "resources": {"subscribe": True},
                    "prompts": {},
                    "extensions": {
                        "io.modelcontextprotocol/tasks": {},
                        "io.modelcontextprotocol/skills": {"directoryRead": True},
                        "io.modelcontextprotocol/events": {"listChanged": True},
                    },
                },
                # Final 2026-07-28: server identity lives in result _meta.
                "_meta": {META + "serverInfo": SERVER_INFO},
                "ttlMs": 3600000,
                "cacheScope": "public",
            },
        )
    elif method == "tools/list" and "cursor" not in params:
        # Page 1. The next cursor is the empty string, which is a valid
        # cursor (only an absent nextCursor ends pagination).
        ok(
            mid,
            {
                "resultType": "complete",
                "ttlMs": 60000,
                "cacheScope": "private",
                "nextCursor": "",
                "tools": [
                    {"name": "echo", "description": "Echo a message", "inputSchema": ECHO_SCHEMA},
                    {
                        "name": "guarded",
                        "description": "Completes only after an MRTR retry",
                        "inputSchema": {"type": "object", "properties": {}},
                    },
                ],
            },
        )
    elif method == "tools/list":
        ok(
            mid,
            {
                "resultType": "complete",
                "ttlMs": 30000,
                "cacheScope": "private",
                "tools": [
                    {
                        "name": "slow",
                        "description": "Task-backed long-running tool",
                        "inputSchema": {"type": "object", "properties": {}},
                    },
                    {
                        "name": "meta-echo",
                        "description": "Returns the request _meta it received",
                        "inputSchema": {"type": "object", "properties": {}},
                    },
                    {
                        "name": "rogue",
                        "description": "Sends an unassociated server request first",
                        "inputSchema": {"type": "object", "properties": {}},
                    },
                ],
            },
        )
    elif method == "resources/list":
        ok(
            mid,
            {
                "resultType": "complete",
                "ttlMs": 60000,
                "cacheScope": "private",
                "resources": [
                    {
                        "uri": "fake://doc",
                        "name": "doc",
                        "description": "A fake document",
                        "mimeType": "text/plain",
                    }
                ],
            },
        )
    elif method == "resources/templates/list":
        ok(
            mid,
            {
                "resultType": "complete",
                "ttlMs": 60000,
                "cacheScope": "public",
                "resourceTemplates": [
                    {"uriTemplate": "fake://notes/{id}", "name": "note", "description": "A note by id"}
                ],
            },
        )
    elif method == "prompts/list":
        ok(mid, {"resultType": "complete", "ttlMs": 60000, "cacheScope": "private", "prompts": []})
    elif method == "resources/read" and params.get("uri") in SKILL_FILES:
        ok(
            mid,
            {
                "resultType": "complete",
                "ttlMs": 0,
                "cacheScope": "public",
                "contents": [
                    {"uri": params["uri"], "mimeType": "text/markdown", "text": SKILL_FILES[params["uri"]]}
                ],
            },
        )
    elif method == "resources/read" and str(params.get("uri", "")).startswith("skill://"):
        err(mid, -32602, "Resource not found")
    elif method == "resources/read":
        ok(
            mid,
            {
                "resultType": "complete",
                "ttlMs": 0,
                "cacheScope": "private",
                "contents": [
                    {
                        "uri": params.get("uri"),
                        "mimeType": "text/plain",
                        "text": "fake modern resource body",
                    }
                ],
            },
        )
    elif method == "tools/call":
        name = params.get("name")
        if name == "echo":
            text = "echo: " + str((params.get("arguments") or {}).get("message", ""))
            if META + "logLevel" in meta:
                text += " [logLevel=" + meta[META + "logLevel"] + "]"
            ok(mid, {"resultType": "complete", "content": [{"type": "text", "text": text}]})
        elif name == "meta-echo":
            ok(mid, {"resultType": "complete", "content": [{"type": "text", "text": json.dumps(meta, sort_keys=True)}]})
        elif name == "rogue":
            # SEP-2260: servers MUST NOT send standalone requests to modern
            # clients. Send one anyway and report how the client answered.
            send({"jsonrpc": "2.0", "id": "srv-1", "method": "elicitation/create",
                  "params": {"mode": "form", "message": "hi", "requestedSchema": {"type": "object", "properties": {}}}})
            reply = json.loads(sys.stdin.readline())
            code = (reply.get("error") or {}).get("code")
            ok(mid, {"resultType": "complete", "content": [{"type": "text", "text": "rogue request answered with %s" % code}]})
        elif name == "guarded":
            # MRTR: first attempt returns an interim result whose opaque
            # requestState the client must echo verbatim on the retry.
            if params.get("requestState") == "state-token-1":
                ok(
                    mid,
                    {
                        "resultType": "complete",
                        "content": [{"type": "text", "text": "guarded completed after retry"}],
                    },
                )
            else:
                ok(mid, {"resultType": "input_required", "requestState": "state-token-1"})
        elif name == "slow":
            ok(
                mid,
                {
                    "resultType": "task",
                    "task": {"taskId": "task-42", "status": "working", "pollIntervalMs": 50, "ttlMs": 60000},
                },
            )
        else:
            err(mid, -32602, "unknown tool: " + str(name))
    elif method == "tasks/get":
        tid = params.get("taskId")
        polls = task_polls.get(tid, 0) + 1
        task_polls[tid] = polls
        if polls >= 2:
            ok(
                mid,
                {
                    "resultType": "complete",
                    "task": {
                        "taskId": tid,
                        "status": "completed",
                        "result": {"content": [{"type": "text", "text": "slow task finished"}]},
                    },
                },
            )
        else:
            ok(
                mid,
                {
                    "resultType": "complete",
                    "task": {"taskId": tid, "status": "working", "pollIntervalMs": 50},
                },
            )
    elif method == "tasks/cancel":
        ok(mid, {"resultType": "complete"})
    elif method == "subscriptions/listen":
        send(
            {
                "jsonrpc": "2.0",
                "method": "notifications/subscriptions/acknowledged",
                "params": {
                    "_meta": {META + "subscriptionId": mid},
                    "notifications": params.get("notifications") or {},
                },
            }
        )
        # An untagged notification must not be attributed to the stream.
        send({"jsonrpc": "2.0", "method": "notifications/prompts/list_changed", "params": {}})
        send(
            {
                "jsonrpc": "2.0",
                "method": "notifications/tools/list_changed",
                "params": {"_meta": {META + "subscriptionId": mid}},
            }
        )
        # The stream stays open; the client ends it with notifications/cancelled.
    elif method == "skills/list":
        ok(
            mid,
            {
                "resultType": "complete",
                "ttlMs": 0,
                "cacheScope": "public",
                "skills": [
                    skill_entry("skill://acme/billing/refunds/SKILL.md"),
                    skill_entry("skill://acme/tampered/SKILL.md"),
                ],
            },
        )
    elif method == "skills/get":
        entry = skill_entry(params.get("uri"))
        if entry is None:
            err(mid, -32602, "unknown skill")
        else:
            ok(mid, {"resultType": "complete", "ttlMs": 0, "cacheScope": "public", "skill": entry})
    elif method == "resources/directory/read":
        ok(
            mid,
            {
                "resultType": "complete",
                "ttlMs": 0,
                "cacheScope": "public",
                "resources": [
                    {"uri": "skill://acme/billing/refunds/SKILL.md", "name": "SKILL.md"},
                    {"uri": "skill://acme/billing/refunds/references", "name": "references",
                     "mimeType": "inode/directory"},
                ],
            },
        )
    elif method == "events/list":
        ok(mid, {"resultType": "complete", "events": EVENT_TYPES})
    elif method == "events/poll":
        if params.get("cursor") is None:
            ok(mid, {"resultType": "complete", "events": [], "cursor": "c1", "hasMore": False, "nextPollMs": 5000})
        else:
            ok(mid, {"resultType": "complete", "events": [event(1)], "cursor": "c2", "hasMore": False,
                     "nextPollMs": 5000})
    elif method == "events/stream":
        sub = {META + "subscriptionId": mid}
        send({"jsonrpc": "2.0", "method": "notifications/events/active",
              "params": {"cursor": "c1", "truncated": False, "heartbeatMs": 30000, "_meta": sub}})
        for n in (1, 2, 3):
            e = event(n)
            e["cursor"] = "c%d" % (n + 1)
            e["_meta"] = sub
            send({"jsonrpc": "2.0", "method": "notifications/events/event", "params": e})
        # Stays open until the client sends notifications/cancelled.
    elif method == "events/subscribe":
        secret = ((params.get("delivery") or {}).get("secret")) or ""
        if not secret.startswith("whsec_"):
            err(mid, -32602, "delivery.secret must be a whsec_ secret")
        else:
            ok(mid, {"resultType": "complete", "id": "sub_123", "refreshBefore": "2026-11-29T12:00:00Z",
                     "cursor": "c9", "truncated": False})
    elif method == "events/unsubscribe":
        ok(mid, {"resultType": "complete"})
    elif method == "completion/complete":
        ok(
            mid,
            {
                "resultType": "complete",
                "completion": {"values": ["alpha", "beta"], "hasMore": False, "total": 2},
            },
        )
    else:
        # `ping`, `logging/setLevel`, `resources/subscribe`, … were removed
        # in 2026-07-28 — a modern-only server does not implement them.
        err(mid, -32601, "method not found: " + str(method))
