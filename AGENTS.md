# mcp2cli — contributor and agent guide

This repo follows the tsok engineering practice. This file holds what is specific to this repo.

## Repo

- Type: C, public repo (practice section 2). GitHub-hosted runners only.
- Default branch: `main`. Squash merge. Conventional-commit PR titles. DCO sign-off on every
  commit (`git commit -s`).
- One project (`tools/release/projects.json`): the Rust crate at the repo root.

| Project | Path | Ships |
|---|---|---|
| mcp2cli | `/` (`src/`, `Cargo.toml`) | binaries (GitHub Release, 6 triples), crate (crates.io), npm (`@mcp2cli-dev/cli` + 4 platform packages), Homebrew (`mcp2cli/homebrew-tap`) |
| site | `site/` (Astro) | https://mcp2cli.dev (GitHub Pages, `deploy.yml`) |

## Commands

```bash
bazel build //...                                   # build everything
bazel test //... --config=local                     # hermetic tests
bazel test //... --config=local --config=network    # tests that fetch the MCP test server from npm
bazel build //... --config=lint                     # clippy
bazel build //... --config=fmt                      # rustfmt check
bazel build //:dist_<triple> --config=release --config=<triple>   # a release archive
bazel run @multitool//tools/cargo-deny:cwd -- --locked check      # dependency policy (deny.toml)
```

Native loop (must stay green): `cargo test --locked`. Site: `pnpm install && pnpm --dir site dev`.

## Rules for this repo

- Dependabot (`.github/dependabot.yml`) opens the dependency PRs. The `lock` job in `pr.yml`
  repins the Bazel lock files on them.
- Third-party versions change only in `Cargo.toml` / `Cargo.lock` (or `pnpm-lock.yaml`). After a
  `Cargo.lock` change run `CARGO_BAZEL_REPIN=1 bazel mod deps` and commit `Cargo.bazel.lock.json`.
- Never edit a version or create a tag. Releases run from `release.yml` (see `docs/release.md`).
- The workflow file name `release.yml` and the environment `release` are bound to npm and
  crates.io trusted publishing. Do not rename them.
- Workflows: only `ci.yml`, `pr.yml`, `release.yml`, `deploy.yml`, `nightly.yml`, `codeql.yml`.
  Another file needs an ADR in `docs/adrs/`. Every `uses:` is pinned to a SHA with the tag in a
  comment. CLI tools come from `tools/tools.lock.json` (`@multitool`), not from marketplace actions.
- A new job in `ci.yml` goes into `gate.needs`. `CI / gate` is the only required check.
- Tests that start other programs: see `tests/support.rs` (pinned test server, no bare `npx`).
- Secrets: never in code, logs, PR text or chat. The repo needs none except the release App key.

## Where things are

| Path | What |
|---|---|
| `src/` | the CLI |
| `tests/` | integration and protocol tests; `tests/fixtures/` fake MCP servers |
| `docs/` | user docs; `docs/release.md` release process; `docs/adrs/` decisions |
| `site/` | the docs site |
| `tools/release/` | release engine config, archive check |
| `tools/npm/`, `tools/homebrew/` | npm package and Homebrew formula generators |
| `tools/tools.lock.json` | pinned CLI tools for CI |
| `platforms/`, `toolchains/` | Bazel target platforms and musl toolchains |
