#!/usr/bin/env python3
"""Hermetic fake MCP server speaking only the 2025-11-25 (legacy) revision.

Requires the classic initialize handshake and answers unknown
pre-initialize methods (like the modern `server/discover` probe) with a
plain method-not-found error, which must drive mcp2cli's fallback to the
legacy handshake. Used by tests/protocol_versions.rs.

With FAKE_LEGACY_SKILLS=1 it also declares the Skills extension in its
initialize capabilities and serves `skills/list` only (no `skills/get`),
the way a 2025-11-25 server can carry an extension.
"""
import hashlib
import json
import os
import sys

SKILLS = bool(os.environ.get("FAKE_LEGACY_SKILLS"))
SKILL_URI = "skill://legacy/notes/SKILL.md"
SKILL_MD = "---\nname: notes\ndescription: Take notes\n---\n# Notes\n"


def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def ok(mid, payload):
    send({"jsonrpc": "2.0", "id": mid, "result": payload})


def err(mid, code, message):
    send({"jsonrpc": "2.0", "id": mid, "error": {"code": code, "message": message}})


initialized = False

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}

    if mid is None:
        if method == "notifications/initialized":
            initialized = True
        continue

    if method == "initialize":
        ok(
            mid,
            {
                "protocolVersion": "2025-11-25",
                "capabilities": dict(
                    {"tools": {}, "logging": {}},
                    **({"extensions": {"io.modelcontextprotocol/skills": {}}} if SKILLS else {}),
                ),
                "serverInfo": {"name": "fake-legacy-server", "version": "1.0.0"},
            },
        )
    elif method == "tools/list":
        ok(
            mid,
            {
                "tools": [
                    {
                        "name": "echo",
                        "description": "Echo a message",
                        "inputSchema": {
                            "type": "object",
                            "properties": {"message": {"type": "string"}},
                            "required": ["message"],
                        },
                    },
                    {
                        # A property named like mcp2cli's --timeout (#25).
                        "name": "wait",
                        "description": "Echo the arguments",
                        "inputSchema": {
                            "type": "object",
                            "properties": {"timeout": {"type": "integer"}},
                        },
                    },
                ]
            },
        )
    elif method == "resources/list":
        ok(mid, {"resources": []})
    elif method == "skills/list" and SKILLS:
        body = SKILL_MD.encode()
        ok(
            mid,
            {
                "skills": [
                    {
                        "uri": SKILL_URI,
                        "frontmatter": {"name": "notes", "description": "Take notes"},
                        "resources": [
                            {
                                "uri": SKILL_URI,
                                "size": len(body),
                                "digest": "sha256:" + hashlib.sha256(body).hexdigest(),
                            }
                        ],
                    }
                ]
            },
        )
    elif method == "resources/read" and SKILLS and params.get("uri") == SKILL_URI:
        ok(mid, {"contents": [{"uri": SKILL_URI, "mimeType": "text/markdown", "text": SKILL_MD}]})
    elif method == "prompts/list":
        ok(mid, {"prompts": []})
    elif method == "tools/call" and params.get("name") == "wait":
        arguments = params.get("arguments") or {}
        ok(mid, {"content": [{"type": "text", "text": "wait args: " + json.dumps(arguments)}]})
    elif method == "tools/call":
        arguments = params.get("arguments") or {}
        ok(
            mid,
            {
                "content": [
                    {"type": "text", "text": "legacy echo: " + str(arguments.get("message", ""))}
                ]
            },
        )
    elif method == "ping":
        ok(mid, {})
    elif method == "logging/setLevel":
        ok(mid, {})
    else:
        err(mid, -32601, "method not found: " + str(method))
