#!/usr/bin/env python3
"""Drive the mcp2cli binary through the official MCP client conformance suite.

The runner (`npx @modelcontextprotocol/conformance client --command ...`) starts
a test server per scenario and runs this script with the server URL as its last
argument, the scenario name in MCP_CONFORMANCE_SCENARIO, the spec revision in
MCP_CONFORMANCE_PROTOCOL_VERSION and scenario data in MCP_CONFORMANCE_CONTEXT.

Everything protocol-level is done by mcp2cli itself: this script only chooses
which CLI commands a user would run for the scenario, the way the reference
TypeScript client chooses SDK calls. It never speaks MCP on its own.

Each run uses a throwaway config and data directory, so it never touches a real
mcp2cli setup. Set MCP2CLI_BIN to test a binary other than target/release.
"""

import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
CONFIG = "conformance"
# The client metadata document URL the conformance authorization server
# accepts for Client ID Metadata Document (CIMD) registration.
CIMD_URL = "https://conformance-test.local/client-metadata.json"
# mcp2cli's advice on an authorization failure, e.g.
#   Run `conformance auth login --scope "mcp:basic"` to re-authorize.
LOGIN_ADVICE = re.compile(r"Run `(" + CONFIG + r" auth login[^`]*)`")


def binary() -> str:
    explicit = os.environ.get("MCP2CLI_BIN")
    if explicit:
        return explicit
    for profile in ("release", "debug"):
        candidate = REPO / "target" / profile / "mcp2cli"
        if candidate.exists():
            return str(candidate)
    sys.exit("mcp2cli binary not found: run `cargo build --release` or set MCP2CLI_BIN")


class Cli:
    def __init__(self, server_url: str, home: Path):
        self.bin = binary()
        self.server_url = server_url
        self.env = dict(os.environ)
        self.env.update(
            {
                "MCP2CLI_CONFIG_DIR": str(home / "config"),
                "MCP2CLI_DATA_DIR": str(home / "data"),
                "MCP2CLI_TELEMETRY": "off",
                "MCP2CLI_AUTH__BROWSER_OPEN_COMMAND": f"{sys.executable} {HERE / 'browser.py'}",
            }
        )
        version = os.environ.get("MCP_CONFORMANCE_PROTOCOL_VERSION")
        args = ["config", "init", "--name", CONFIG, "--app", "bridge", "--endpoint", server_url]
        if version in ("2025-11-25", "2026-07-28"):
            args += ["--protocol-version", version]
        self.run(args, check=True, scoped=False)
        self.config_file = home / "config" / "configs" / f"{CONFIG}.yaml"
        # Follow mcp2cli's own "run `<config> auth login ...`" advice, like a user.
        self.relogin = True

    def add_auth_config(self, lines: str) -> None:
        """Append keys under the config's `auth:` section."""
        text = self.config_file.read_text()
        self.config_file.write_text(text.replace("\nauth:\n", "\nauth:\n" + lines, 1))

    def run(self, args, *, inputs=None, check=False, scoped=True, interactive=False):
        proc = self._run(args, inputs=inputs, scoped=scoped, interactive=interactive)
        # When a command fails with mcp2cli's advice to (re-)authorize — a
        # first login, an expired or rejected token, an insufficient_scope
        # step-up — do what it says once and retry, as a user would.
        advice = LOGIN_ADVICE.search(proc.stderr) if scoped and self.relogin else None
        if proc.returncode != 0 and advice:
            login = shlex.split(advice.group(1))[1:]
            if self._run(login, interactive=True).returncode == 0:
                proc = self._run(args, inputs=inputs, scoped=scoped, interactive=interactive)
        if check and proc.returncode != 0:
            raise SystemExit(f"mcp2cli exited {proc.returncode}: {' '.join(args)}")
        return proc

    def _run(self, args, *, inputs=None, scoped=True, interactive=False):
        argv = [self.bin]
        if scoped:
            argv += [CONFIG, "--timeout", "20"]
            if not interactive:
                argv.append("--non-interactive")
            if inputs is not None:
                argv += ["--input-json", json.dumps(inputs)]
        argv += list(args)
        log("$ " + " ".join(argv[1:]))
        started = time.monotonic()
        proc = subprocess.run(
            argv, env=self.env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=120
        )
        log(f"  (exit {proc.returncode} in {time.monotonic() - started:.1f}s)")
        if proc.stdout.strip():
            log(proc.stdout.rstrip())
        if proc.stderr.strip():
            log(proc.stderr.rstrip())
        return proc

    def json(self, args, **kwargs):
        proc = self.run(list(args) + ["--json"], **kwargs)
        try:
            return json.loads(proc.stdout).get("data") or {}
        except ValueError:
            return {}

    # --- user-level operations ------------------------------------------------

    def tools(self, **kwargs):
        return self.json(["tool", "list"], **kwargs).get("items", [])

    def call(self, name, arguments=None, **kwargs):
        args = ["tool", "call", name]
        if arguments:
            args += ["--args-json", json.dumps(arguments)]
        return self.run(args, **kwargs)


def log(message: str) -> None:
    print(message, file=sys.stderr, flush=True)


def context() -> dict:
    raw = os.environ.get("MCP_CONFORMANCE_CONTEXT")
    return json.loads(raw) if raw else {}


# --- scenarios ----------------------------------------------------------------


def basic(cli: Cli) -> None:
    tools = cli.tools(check=True)
    if tools:
        cli.call(tools[0]["id"], {"a": 2, "b": 3}, check=True)


def list_only(cli: Cli) -> None:
    cli.tools(check=True)


def schema_preservation(cli: Cli) -> None:
    tools = {tool["id"]: tool for tool in cli.tools(check=True)}
    focal = tools.get("json_schema_2020_12_tool")
    if not focal:
        raise SystemExit("focal tool json_schema_2020_12_tool not listed")
    cli.call("json_schema_echo", {"schema": focal["inputSchema"]}, check=True)


def elicitation_defaults(cli: Cli) -> None:
    # Accept the form without supplying any field: the client must fill in the
    # schema defaults before answering.
    cli.call("test_client_elicitation_defaults", inputs={}, check=True)


def sse_retry(cli: Cli) -> None:
    cli.call("test_reconnection", check=True)


def request_metadata(cli: Cli) -> None:
    cli.tools(check=True)


def mrtr(cli: Cli) -> None:
    answers = {"confirmed": True}
    cli.call("test_mrtr_echo_state", inputs=answers)
    cli.call("test_mrtr_unrelated")
    cli.call("test_mrtr_no_state", inputs=answers)
    cli.call("test_mrtr_no_result_type")


def standard_headers(cli: Cli) -> None:
    for tool in cli.tools():
        cli.call(tool["id"])
    resources = cli.json(["resource", "list"]).get("items", [])
    for resource in resources:
        cli.run(["resource", "read", resource.get("uri") or resource["id"]])
    prompts = cli.json(["prompt", "list"]).get("items", [])
    for prompt in prompts:
        cli.run(["prompt", "get", prompt["id"]])


def custom_headers(cli: Cli) -> None:
    cli.tools()
    for call in context().get("toolCalls", []):
        cli.call(call["name"], call.get("arguments"))


def invalid_tool_headers(cli: Cli) -> None:
    # Try every tool the server advertised. mcp2cli must refuse the ones whose
    # x-mcp-header annotations are invalid and still call the valid one.
    for tool in cli.tools():
        cli.call(tool["id"])


def skills_verify(cli: Cli) -> None:
    # Load each skill, then read one of its supporting files. A verifying
    # client stops at the first step when the listing and the served SKILL.md
    # disagree, so the supporting file is never read.
    for skill in cli.json(["skills", "list"]).get("skills", []):
        name = skill.get("name") or skill.get("frontmatter", {}).get("name")
        if cli.run(["skills", "read", name]).returncode != 0:
            continue
        supporting = [
            entry["uri"]
            for entry in skill.get("resources", [])
            if not entry.get("uri", "").endswith("/SKILL.md")
        ]
        for uri in supporting:
            cli.run(["skills", "read", name, "--file", uri.split(f"skill://{name}/", 1)[-1]])


def skills_no_prefetch(cli: Cli) -> None:
    cli.run(["skills", "list"])


def auth(cli: Cli) -> None:
    ctx = context()
    if ctx.get("client_id") and ctx.get("issuer"):
        # Pre-registered credentials, bound to the issuer that issued them.
        cli.env["CONFORMANCE_CLIENT_SECRET"] = ctx.get("client_secret", "")
        cli.add_auth_config(
            "  clients:\n"
            f"    {json.dumps(ctx['issuer'])}:\n"
            f"      client_id: {json.dumps(ctx['client_id'])}\n"
            + ("      client_secret_env: CONFORMANCE_CLIENT_SECRET\n" if ctx.get("client_secret") else "")
        )
    cli.env["MCP2CLI_AUTH__CLIENT_METADATA_URL"] = CIMD_URL
    # The first command meets a 401; mcp2cli advises `auth login`, which
    # Cli.run follows through browser.py, the stand-in for the user.
    cli.tools()
    cli.call("test-tool")


def issuer_of(server_url: str) -> str:
    """The authorization server's issuer, as a user would look it up: Protected
    Resource Metadata names the server, its metadata names the issuer."""
    url = urllib.parse.urlsplit(server_url)
    origin = f"{url.scheme}://{url.netloc}"
    for prm in (f"{origin}/.well-known/oauth-protected-resource{url.path}",
                f"{origin}/.well-known/oauth-protected-resource"):
        try:
            with urllib.request.urlopen(prm, timeout=10) as response:
                server = json.load(response)["authorization_servers"][0]
            break
        except Exception:
            continue
    else:
        raise SystemExit("no protected resource metadata")
    as_url = urllib.parse.urlsplit(server)
    metadata = f"{as_url.scheme}://{as_url.netloc}/.well-known/oauth-authorization-server{as_url.path.rstrip('/')}"
    with urllib.request.urlopen(metadata, timeout=10) as response:
        return json.load(response)["issuer"]


def client_credentials(cli: Cli) -> None:
    """Machine-to-machine: a client_credentials client in auth.clients, and no
    `auth login` — mcp2cli gets the token itself on the first 401."""
    ctx = context()
    lines = (
        "  clients:\n"
        f"    {json.dumps(issuer_of(cli.server_url))}:\n"
        f"      client_id: {json.dumps(ctx['client_id'])}\n"
        "      grant_type: client_credentials\n"
    )
    if ctx.get("private_key_pem"):
        cli.env["CONFORMANCE_PRIVATE_KEY"] = ctx["private_key_pem"]
        lines += "      private_key_env: CONFORMANCE_PRIVATE_KEY\n"
        if ctx.get("signing_algorithm"):
            lines += f"      signing_alg: {ctx['signing_algorithm']}\n"
    if ctx.get("client_secret"):
        cli.env["CONFORMANCE_CLIENT_SECRET"] = ctx["client_secret"]
        lines += "      client_secret_env: CONFORMANCE_CLIENT_SECRET\n"
    cli.add_auth_config(lines)
    cli.relogin = False
    cli.tools()
    cli.call("test-tool")


SCENARIOS = {
    "auth/client-credentials-jwt": client_credentials,
    "auth/client-credentials-basic": client_credentials,
    "initialize": basic,
    "tools_call": basic,
    "json-schema-ref-no-deref": list_only,
    "json-schema-2020-12-preservation": schema_preservation,
    "elicitation-sep1034-client-defaults": elicitation_defaults,
    "sse-retry": sse_retry,
    "request-metadata": request_metadata,
    "sep-2322-client-request-state": mrtr,
    "http-standard-headers": standard_headers,
    "http-custom-headers": custom_headers,
    "http-invalid-tool-headers": invalid_tool_headers,
    "sep-2640-client-no-prefetch": skills_no_prefetch,
    "sep-2640-client-verify-digest": skills_verify,
    "sep-2640-client-verify-size": skills_verify,
    "sep-2640-client-verify-frontmatter": skills_verify,
}


def main() -> int:
    scenario = os.environ.get("MCP_CONFORMANCE_SCENARIO", "")
    if len(sys.argv) < 2 or not scenario:
        sys.exit("usage: MCP_CONFORMANCE_SCENARIO=<name> client.py <server-url>")
    handler = SCENARIOS.get(scenario) or (auth if scenario.startswith("auth/") else None)
    if handler is None:
        sys.exit(f"unsupported scenario: {scenario}")
    with tempfile.TemporaryDirectory(prefix="mcp2cli-conformance-") as home:
        handler(Cli(sys.argv[-1], Path(home)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
