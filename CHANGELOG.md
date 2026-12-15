# Changelog

## 0.2.8 (2026-12-15)

### Fixes

- **deps:** serde_json 1.0.157 (RUSTSEC-2026-0649/0650/0659); drop yanked crates (#33) (d6b088d)
- a tool flag named like a runtime flag goes to the tool instead of panicking (#32) (5b44c0d)
- refuse --header with --stdio and --env with --url (#24) (d0be30b)
- **release:** pack the npm packages before the artifact upload; smoke test them (#30) (28bc4eb)

## 0.2.7 (2026-12-11)

### Features

- custom HTTP request headers for Streamable HTTP servers

### ❤️ Thank You

- Andrii Tsok

## 0.2.6 (2026-12-09)

### Features

- **auth:** OAuth client_credentials grant with client secret or private_key_jwt

### ❤️ Thank You

- Andrii Tsok

## 0.2.5 (2026-12-09)

### Fixes

- report why a named config failed to load instead of "not found"

### ❤️ Thank You

- Andrii Tsok

## 0.2.4 (2026-12-08)

### Features

- pass the official MCP client conformance suite

### ❤️ Thank You

- Andrii Tsok

## 0.2.3 (2026-12-01)

### Fixes

- **deps:** update sha2 to 0.11.3

### Docs

- install from npm (@mcp2cli-dev/cli) and crates.io

### ❤️ Thank You

- Andrii Tsok

## 0.2.2 (2026-11-30)

### Fixes

- **npm:** publish the runtime as @mcp2cli-dev/cli

### ❤️ Thank You

- Andrii Tsok

## 0.2.1 (2026-11-29)

### Fixes

- **npm:** publish platform packages under the @mcp2cli-dev scope

### ❤️ Thank You

- Andrii Tsok

## 0.2.0 (2026-11-29)

### Features

- **auth:** MCP 2026-07-28 authorization parity
- **mcp:** MCP 2026-07-28 final-revision parity, Skills and Events extensions
- ⚠️  **mcp:** MCP 2026-07-28 final parity, Skills/Events extensions, auth, and dependency updates

### Docs

- MCP 2026-07-28 final parity, SEP matrix, Skills/Events/watch guide
- ⚠️  upgrade notes for 0.2.0
- **auth:** document MCP 2026-07-28 authorization support and config

### ⚠️  Breaking Changes

- **mcp:** MCP 2026-07-28 final parity, Skills/Events extensions, auth, and dependency updates
- upgrade notes for 0.2.0
  discovery now honors MCP 2026-07-28 cache hints by
  default (stale lists are re-fetched before a command runs; set
  discovery.server_ttl: false to opt out), follows every nextCursor page and
  lists resource templates; auth login no longer falls back to the
  authorization server's scopes_supported, and branded CLIs without an
  explicit branding.builtin_commands list gain the watch/skills/events
  built-ins. See docs/upgrading.md.
  Claude-Session: https://claude.ai/code/session_01FYoRGh17vc3N1zkpw4PkdL

### ❤️ Thank You

- Andrii Tsok

## 0.1.10 (2026-09-21)

### Features

- **cli:** publish an MCP server as a CLI under its own name

### Fixes

- **auth:** stop the OAuth callback racing the browser on macOS

### Docs

- branded CLI reference and publishing walkthrough

### ❤️ Thank You

- Andrii Tsok

## 0.1.9 (2026-09-20)

### Fixes

- **cli:** accept required fields from every argument form on mapped tools

### ❤️ Thank You

- Andrii Tsok

## 0.1.8 (2026-07-23)

### Features

- **telemetry:** migrate to telemetry.mcp2cli.dev, fix delivery, add insights

### ❤️ Thank You

- Andrii Tsok

## 0.1.7 (2026-07-23)

### Features

- **tls:** trust SSL_CERT_FILE custom CA certificates

### ❤️ Thank You

- Andrii Tsok

## 0.1.6 (2026-07-09)

### Features

- **mcp:** support MCP 2026-07-28 alongside 2025-11-25 with auto negotiation

### ❤️ Thank You

- Andrii Tsok

## 0.1.5 (2026-06-10)

### Fixes

- **auth,transport:** send bearer token over HTTPS and honor CI flags
- **cli:** stop `jobs list` panicking and show the real alias in help
- **cli:** render dynamic --help/--version instead of falling through

### Docs

- rename `work` sample to `email` app alias and fix CLI/auth/transport drift

### ❤️ Thank You

- Andrii Tsok

## 0.1.4 (2026-04-19)

### Fixes

- **cargo:** shorten keywords so crates.io accepts them

### ❤️ Thank You

- Andrii Tsok

## 0.1.3 (2026-04-19)

### Fixes

- **release:** patch Cargo.lock textually instead of via cargo check

### ❤️ Thank You

- Andrii Tsok

## 0.1.2 (2026-04-19)

### Fixes

- **ci:** use shasum on macOS where sha256sum is absent
- **install:** strip com.apple.quarantine so macOS Gatekeeper doesn't block
- **release:** backtick <Code> in changelog so GitHub doesn't parse it as HTML
- **release:** fan version bump out to Cargo.toml / Cargo.lock / llms-full.txt
- **release:** consolidate Nx git config at top level

### Docs

- correct time-to-first-command from 5 min to under a minute

### ❤️ Thank You

- Andrii Tsok

## 0.1.1 (2026-04-19)

### Features

- **release:** Nx release + multi-arch binary workflow + SHA256 install.sh
- **site:** add Astro-powered landing page + docs site for GitHub Pages
- **site:** switch to mcp2cli.dev custom domain
- **site:** fix terminal, add copy buttons + mermaid diagrams
- **site:** zsh-style code blocks, reorder landing, simplify hero CTAs
- **site:** one-command installer + subtle light-mode code blocks
- **site:** streamline header/footer
- **site:** render landing terminal through `<Code>` so it matches code blocks exactly
- **site:** MCP favicon, dark-by-default theme, brighter dark code palette
- **site:** bash-highlighted terminal + brighter dark-mode code palette
- **site:** add Demo header above the landing terminal
- **site:** vesper code theme, cool-slate light-mode code surface
- **site:** add INSTALL.md + SKILL.md to footer, relabel LLMs.txt
- **site:** replace cargo install fallback with AI-agent prompt
- **site:** interactive CLI demo on the landing (mpp.dev pattern)
- **site:** theme-aware interactive terminal + install section polish
- **site:** section anchors + rename demo eyebrow
- **site:** monochrome code-block theme matches interactive terminal
- **site:** unify code-block chrome between docs and interactive terminal
- **site:** restore zsh-style colour palette + highlight interactive terminal commands
- **site:** wizard stays as scrollback after a pick, TUI-style
- **site:** always tail the terminal + favicon as header logo
- **site:** switch dark code theme from vesper to one-dark-pro
- **site:** one-light theme + reliable terminal auto-tail
- **site:** turn protocol coverage into a card grid with direction arrows
- **site:** script the interactive terminal to cycle through fresh picks
- **site:** TSOK attribution sentence in footer
- **site:** emit OTLP/HTTP spans for page_view, link_click, code_copied
- **telemetry:** wire real HTTP shipping to telemetry.mcp2cli.dev/ingest
- **telemetry:** OTLP/HTTP JSON + web→install→first-run attribution
- **telemetry:** decouple CLI telemetry from website / installer

### Fixes

- **ci:** pnpm version-conflict + formatting drift
- **site:** drop duplicate H1 on every docs page
- **site:** stop interactive terminal from scrolling the page when the wizard appears
- **site:** align interactive-terminal palette to Shiki's bash colours
- **site:** finish aligning interactive-terminal palette with Shiki
- **site:** dark-mode code blocks actually render dark colours
- **site:** give the MCP-spec icon visible hover feedback
- **site:** add vertical gap between adjacent code blocks
- **site:** anchor targets no longer hidden behind sticky header
- **site:** resolve relative .md and repo-source links in docs
- **site:** give the 'Copied!' tooltip readable foreground

### Refactors

- **site:** smooth terminal auto-tail

### Docs

- improve source comments, remove internal docs, rewrite protocol coverage
- label bare code fences with inferred languages
- expose all three install flows on Getting Started + Install
- **install:** lead with the curl install.sh one-liner

### ❤️ Thank You

- Andrii Tsok