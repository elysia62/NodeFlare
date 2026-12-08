#!/bin/sh
set -eu

asset=$(mktemp "${TMPDIR:-/tmp}/nodeflare-theme-client.XXXXXX")
trap 'rm -f -- "$asset"' EXIT
bun build backend/src/theme-client.ts --target browser --format iife \
  --banner '// Generated from theme-client.ts by bun run build:theme-client.' --outfile "$asset"
if ! cmp -s "$asset" backend/src/theme-client.js; then
  echo 'Run bun run build:theme-client to update the embedded browser asset.' >&2
  exit 1
fi
