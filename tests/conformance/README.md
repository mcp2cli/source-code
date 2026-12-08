# MCP conformance (client)

mcp2cli is tested as an MCP client against the official
[MCP conformance suite](https://github.com/modelcontextprotocol/conformance).
For each scenario the suite starts a test server, runs `client.py <server-url>`,
records the traffic, and grades it against the specification.

`client.py` only decides which `mcp2cli` commands a user would run for the
scenario (list the tools, call one, log in, read a skill…) — every MCP message
on the wire comes from the `mcp2cli` binary. It uses a throwaway config and
data directory per scenario, and `browser.py` stands in for the user's browser
during OAuth logins (the test authorization server approves immediately).

## Run it

```sh
cargo build --release
CONFORMANCE=@modelcontextprotocol/conformance@0.2.0-alpha.12   # the version CI pins

# Everything a spec revision requires of a client, on that revision's wire
npx -y $CONFORMANCE client --command "python3 tests/conformance/client.py" --requirements 2025-11-25
npx -y $CONFORMANCE client --command "python3 tests/conformance/client.py" --requirements 2026-07-28

# Every client scenario, against the known-gaps baseline
npx -y $CONFORMANCE client --command "python3 tests/conformance/client.py" \
  --suite all --expected-failures tests/conformance/expected-failures.yml

# One scenario, with its results under ./results
npx -y $CONFORMANCE client --command "python3 tests/conformance/client.py" \
  --scenario auth/scope-step-up --spec-version 2026-07-28
```

`MCP2CLI_BIN` selects a different binary (default: `target/release/mcp2cli`,
then `target/debug/mcp2cli`).

## Known gaps

[`expected-failures.yml`](expected-failures.yml) lists the scenarios mcp2cli
does not pass. All are optional authorization extensions that no specification
revision requires. The runner fails when a listed scenario starts passing, so
remove its entry along with the change that fixes it.

## Adding a scenario

When the suite gains a client scenario, `client.py` exits with
`unsupported scenario: <name>`. Read the scenario under
`src/scenarios/client/` in the conformance repository (and the reference
client in `examples/clients/typescript/everything-client.ts`), then map it to
the CLI commands a user would run in `SCENARIOS`.
