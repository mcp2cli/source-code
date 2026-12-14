# npm distribution

`build.mjs` assembles the npm packages for a release from the archives that the
`release` workflow builds. The `packages` job in that workflow runs it and the
`publish-npm` job publishes the result; nothing here is a workspace package.

| Package | Contents |
|---------|----------|
| `@mcp2cli-dev/cli` | The launcher (`bin/mcp2cli.js`) and the `run()` / `binaryPath()` API in `lib/`. No binary |
| `@mcp2cli-dev/linux-x64`, `@mcp2cli-dev/linux-arm64` | The static musl binary |
| `@mcp2cli-dev/darwin-x64`, `@mcp2cli-dev/darwin-arm64` | The native macOS binary |

`@mcp2cli-dev/cli` lists the four platform packages as `optionalDependencies` pinned to
its own version; their `os`/`cpu` fields make npm install exactly one. There is
no postinstall script and no download at install time.

Linux ships the musl builds on purpose: the glibc builds require whatever glibc
the CI runner had, which excludes older distributions.

CLIs scaffolded by `mcp2cli package init` depend on the `@mcp2cli-dev/cli` package and
call `run()` from their own `bin` script, so its API in
`templates/mcp2cli/lib/index.js` is public — keep `index.d.ts` in step.

## Local smoke test

```sh
cargo build --release
node tools/npm/build.mjs --version 0.0.0-dev --out /tmp/npm-dist \
  --binary linux-x64=target/release/mcp2cli
(cd /tmp/npm-dist/linux-x64 && npm pack) && (cd /tmp/npm-dist/mcp2cli && npm pack)
```

Install both tarballs into a scratch project and run `npx @mcp2cli-dev/cli --version`.

## Publishing

Requires the npm organization `mcp2cli-dev` (for the `@mcp2cli-dev/*` scope). The
`publish-npm` job in `.github/workflows/release.yml` (environment `release`) uses npm
trusted publishing (GitHub OIDC): no token is stored. Each of the five packages
(`@mcp2cli-dev/cli`, `@mcp2cli-dev/linux-x64`, `@mcp2cli-dev/linux-arm64`,
`@mcp2cli-dev/darwin-x64`, `@mcp2cli-dev/darwin-arm64`) must list repository
`mcp2cli/source-code`, workflow `release.yml` and environment `release` as a trusted
publisher.
Trusted publishers can only be added to packages that exist, so a brand-new
package needs one token-based publish first.
