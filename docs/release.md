# Release process

Maintainer-facing. End-users should follow the [install
guide](files/install.md) instead.

## Shape

One manual workflow does the whole release: **Release**
(`.github/workflows/release.yml`), built on the shared `tsok-org/.github`
v6 actions and Bazel. Inputs: `channel` (`stable`, `rc`, `canary`) and
`dry-run` (default **on**), `force` (release even when no commit since the
last tag asks for a bump; the version then gets a patch bump).

1. **plan**: the release engine reads conventional commits since the last
   `v*` tag and picks the next version (config: `tools/release/projects.json`).
2. **cut**: writes the version into `Cargo.toml`, `Cargo.lock`, `BUILD.bazel`
   and `docs/files/llms-full.txt`, repins the Bazel crate lock
   (`afterVersion`: the crate_universe digest covers `Cargo.toml`), commits
   `chore(release): vX.Y.Z`, tags `vX.Y.Z` and pushes.
3. **build**: `bazel build //:dist_<triple>` on GitHub-hosted runners, one
   `tar.xz` per target. `tools/release/verify-archive.sh` checks that each
   binary has the right CPU and C library (musl builds must be static).
   **windows** builds native MSVC ZIPs with Cargo and checks the version of
   each extracted executable before uploading it with a SHA-256 sidecar.
4. **packages**: assembles the npm packages (`tools/npm/build.mjs`).
5. **github-release**: signs and attests the archives and creates the GitHub
   Release with the notes from the cut.
6. **publish-npm** and **publish-crates** (environment `release`): trusted
   publishing over GitHub OIDC. No token is stored. Both skip a version that
   already exists, so a failed run can be re-run.
7. **homebrew** (stable only): writes `Formula/mcp2cli.rb` in
   [mcp2cli/homebrew-tap](https://github.com/mcp2cli/homebrew-tap). The
   `packages` job renders it from `tools/homebrew/mcp2cli.rb.in` with the
   archive checksums (also in a dry run, as the `homebrew` artifact). The
   release App (`tsok-bot`) needs access to the tap repository.

Dependencies: the CI job `deps` runs `cargo deny --locked check` (advisories,
yanked crates, licenses, sources; policy in `deny.toml`) and `osv-scanner` on
every lockfile. `nightly.yml` runs both advisory checks every day. The tools are
pinned in `tools/tools.lock.json` (`bazel run @multitool//tools/<name>:cwd`).

The cut also adds the release notes to the top of `CHANGELOG.md` (in the
release commit).

`site/public/install.sh` discovers the newest tag via
`https://github.com/mcp2cli/source-code/releases/latest` and
pulls the matching archive.

## Channels

| `channel` | Version      | npm dist-tag | GitHub Release |
|-----------|--------------|--------------|----------------|
| `stable`  | `X.Y.Z`      | `latest`     | latest         |
| `rc`      | `X.Y.Z-rc.N` | `next`       | prerelease     |
| `canary`  | `X.Y.Z-canary.YYYYMMDD.RUN` | `canary` | prerelease |

## Dry run

A dry run (the default) runs every step except the push and the publish:
the cut writes the planned version without a commit, the builds and the npm
packages use that version, `npm publish` and `cargo publish` run with
`--dry-run`. Nothing reaches the remote. Read the run summary for the
planned version.

## Build targets

| Triple | Runner | Binary |
|---|---|---|
| `x86_64-unknown-linux-gnu` | `ubuntu-24.04` | dynamic (glibc) |
| `x86_64-unknown-linux-musl` | `ubuntu-24.04` | static |
| `aarch64-unknown-linux-musl` | `ubuntu-24.04` (cross) | static |
| `aarch64-unknown-linux-gnu` | `ubuntu-24.04-arm` | dynamic (glibc) |
| `aarch64-apple-darwin` | `macos-15` | Mach-O arm64 |
| `x86_64-apple-darwin` | `macos-15` (cross) | Mach-O x86_64 |
| `x86_64-pc-windows-msvc` | `windows-2025` | PE x64 |
| `aarch64-pc-windows-msvc` | `windows-11-arm` | PE ARM64 |

Build locally with `bazel build //:dist_<triple> --config=<triple>` on Unix
or `cargo build --locked --release --target <triple>` on Windows. The ZIPs
are GitHub Release assets only; npm and Homebrew still use the Unix archives.

The musl builds use the hermetic `toolchains_musl` compiler, so they
need no system packages.

## Re-driving a failed job

**Actions → Release → failing run → Re-run failed jobs**. The publish
steps skip versions that already exist.

## Yanking a release

1. `git tag -d vX.Y.Z && git push origin :vX.Y.Z` — delete the tag.
2. Delete the GitHub Release via the UI (tick *Delete the git
   tag when you delete the release*).
3. If the buggy version has been pulled by users, push a patch:
   commit `fix: ...` and let the next release cut a `X.Y.Z+1`.
   Don't try to reuse a yanked tag.

## What the Release workflow needs

| Name | Type | Purpose |
|---|---|---|
| `OPERATOR_GITHUB_APPLICATION_ID` | variable | GitHub App that pushes the release commit and tag past the `main` protection |
| `OPERATOR_GITHUB_APP_PRIVATE_KEY` | secret | Private key for the app above |
| environment `release` | environment | The publish jobs run in it; deployments only from `main` |

npm and crates.io trust the workflow by OIDC: each of the five npm packages
and the `mcp2cli` crate lists repository `mcp2cli/source-code`, workflow
`release.yml` and environment `release` as a trusted publisher. Changing
that needs a package owner with 2FA.
