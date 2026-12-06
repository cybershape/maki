#!/usr/bin/env bash
# Enforces clippy.toml disallowed-methods outside their designated call sites.
# Complements `just lint`: fast, names the fix in the error, and runs without a full compile.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

die() {
  echo "check_clippy_allowlist: $*" >&2
  exit 1
}

if ! command -v rg >/dev/null 2>&1; then
  die "ripgrep (rg) is required"
fi

RG=(rg --no-heading -n --glob '*.rs' --glob '!target/**')

hits="$("${RG[@]}" 'Uuid::(new_v4|new_v7|now_v7)\(' --glob '!maki-storage/src/id.rs' || true)"
if [[ -n "$hits" ]]; then
  die $'direct uuid::Uuid id APIs outside maki-storage/src/id.rs\nuse MakiId::generate or id::wire_uuid_v7_hyphenated instead:\n'"$hits"
fi

hits="$("${RG[@]}" 'Thread::into_async' || true)"
if [[ -n "$hits" ]]; then
  die $'mlua::Thread::into_async is banned; use Function::call_async (AGENTS.md Drop invariant):\n'"$hits"
fi

echo "check_clippy_allowlist: ok"