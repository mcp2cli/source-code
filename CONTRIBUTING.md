# Contributing

Thank you for your interest in mcp2cli.

## Before you start

- Open an issue first for a change larger than a small fix.
- Read `AGENTS.md`: it lists the build commands and the repo rules.

## Pull requests

- Title: a conventional commit (`feat(cli): add --json output`, `fix: …`). The title becomes the
  commit message (squash merge) and decides the next version.
- Every commit needs a DCO sign-off: `git commit -s`. It certifies the
  [Developer Certificate of Origin](https://developercertificate.org/).
- `CI / gate` must be green.
- One logical change per pull request.

## Build and test

```bash
bazel test //... --config=local
```

`cargo test --locked` works too. Optional local hooks: `lefthook install` (`lefthook.yml`).

## Licence

By contributing you agree that your contribution is licensed under the Apache License 2.0
(see `LICENSE`).
