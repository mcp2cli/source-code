#!/usr/bin/env bash
# Write the Homebrew formula for one release to stdout.
# Usage: render.sh <version> <SHA256SUMS file>
set -euo pipefail
version=$1 sums=$2
template=$(dirname "$0")/mcp2cli.rb.in
out=$(sed "s/@VERSION@/$version/g" "$template")
for triple in aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-musl x86_64-unknown-linux-musl; do
  file="mcp2cli-$version-$triple.tar.xz"
  sha=$(awk -v f="$file" '$2 == f || $2 == "*" f { print $1 }' "$sums")
  if ! [[ $sha =~ ^[0-9a-f]{64}$ ]]; then
    echo "render.sh: no sha256 for $file in $sums" >&2
    exit 1
  fi
  out=${out//"@SHA_$triple@"/$sha}
done
if grep -q '@[A-Za-z_0-9-]*@' <<<"$out"; then
  echo "render.sh: placeholder left in the formula" >&2
  exit 1
fi
printf '%s\n' "$out"
