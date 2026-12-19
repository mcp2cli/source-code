#!/usr/bin/env bash
# Check that a release archive holds a binary for the triple in its name.
# A platform config that silently builds for the host gives a host binary
# with the right file name; this check stops that before anything ships.
#
#   tools/release/verify-archive.sh dist/mcp2cli-0.3.0-x86_64-unknown-linux-musl.tar.xz
set -euo pipefail

archive="$1"
name="$(basename "$archive" .tar.xz)"          # mcp2cli-<version>-<triple>
triple=""
for t in x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu x86_64-unknown-linux-musl \
         aarch64-unknown-linux-musl aarch64-apple-darwin x86_64-apple-darwin; do
  case "$name" in *-"$t") triple="$t" ;; esac
done
case "$triple" in
  x86_64-unknown-linux-gnu)   want='ELF 64-bit.*x86-64.*dynamically linked' ;;
  aarch64-unknown-linux-gnu)  want='ELF 64-bit.*ARM aarch64.*dynamically linked' ;;
  x86_64-unknown-linux-musl)  want='ELF 64-bit.*x86-64.*static' ;;
  aarch64-unknown-linux-musl) want='ELF 64-bit.*ARM aarch64.*static' ;;
  aarch64-apple-darwin)       want='Mach-O 64-bit.*arm64' ;;
  x86_64-apple-darwin)        want='Mach-O 64-bit.*x86_64' ;;
  *) echo "verify-archive: unknown triple '$triple' in $archive" >&2; exit 1 ;;
esac

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
tar -xJf "$archive" -C "$work"
for f in mcp2cli LICENSE README.md; do
  [ -f "$work/$name/$f" ] || { echo "verify-archive: $name/$f is missing" >&2; exit 1; }
done
desc="$(file -b "$work/$name/mcp2cli")"
if ! grep -Eq "$want" <<<"$desc"; then
  echo "verify-archive: $archive: want /$want/, got: $desc" >&2
  exit 1
fi
# The crate list for SBOM scanners (tools/auditable). A linker drops an
# unreferenced section without an error, so look for it in the final binary.
if ! LC_ALL=C grep -aq '{"packages":\[{"dependencies":' "$work/$name/mcp2cli"; then
  echo "verify-archive: $archive: the binary carries no crate list (.dep-v0)" >&2
  exit 1
fi
echo "ok $triple: $desc"
