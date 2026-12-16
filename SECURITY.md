# Security policy

## Report a vulnerability

Do not open a public issue. Use GitHub private vulnerability reporting:
<https://github.com/mcp2cli/source-code/security/advisories/new>
("Security" tab → "Report a vulnerability").

We answer within 3 working days and tell you the plan for a fix.

## Supported versions

Only the newest release gets security fixes.

## Verify a release

Every release archive has a cosign keyless signature, a provenance attestation and an SBOM.
The npm packages have npm provenance.

```bash
gh attestation verify mcp2cli-<version>-<triple>.tar.xz --repo mcp2cli/source-code
cosign verify-blob --bundle mcp2cli-<version>-<triple>.tar.xz.sigstore.json \
  --certificate-identity-regexp '^https://github.com/mcp2cli/source-code/\.github/workflows/release\.yml@' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  mcp2cli-<version>-<triple>.tar.xz
npm audit signatures   # in a project that installed @mcp2cli-dev/cli
```
