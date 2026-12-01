#!/usr/bin/env bash
# ADR 0037 rule 1: inner layers never name outer ones, and domain and application do no I/O.
# Checks product code only: `tests.rs` files are skipped (tests may build fixtures however they need).
# Exit 1 and one line per breach (file:line: what) when a rule is broken.
set -euo pipefail
cd "$(dirname "$0")/.."

# The old module paths `lib.rs` re-exports, by the layer they live in.
domain_alias='limits|log|registry'
application_alias='app|commands'
adapters_alias='agent|mcp|openai|ui'
infra_alias='transcript|worktree|writer_lock|runner'

io='\b(tokio|reqwest|crossterm|ratatui|notify_debouncer_mini|libc)::|std::(fs|process|net|os)\b'
path() { echo "crate::($1)\\b"; }

failed=0
check() { # layer folder, forbidden pattern, what it means
  local hits
  hits=$(grep -rnE --include='*.rs' "$2" "src/$1" | grep -v '/tests\.rs:' || true)
  if [ -n "$hits" ]; then
    echo "$hits" | sed "s|\$|   <- $3|"
    failed=1
  fi
}

check domain "$io" "domain does no I/O"
check domain "$(path "application|adapters|infra|$application_alias|$adapters_alias|$infra_alias")" \
  "domain names an outer layer"
check application "$io" "application does no I/O"
check application "$(path "adapters|infra|$adapters_alias|$infra_alias")" \
  "application names adapters or infra"
check adapters "$(path "infra|$infra_alias")" "adapters name infra"
for a in agent mcp openai ui; do
  others=$(echo "$adapters_alias" | tr '|' '\n' | grep -vx "$a" | paste -sd'|' -)
  hits=$(grep -nE "$(path "adapters::($others)|$others")" "src/adapters/$a.rs" || true)
  if [ -n "$hits" ]; then
    echo "$hits" | sed "s|^|src/adapters/$a.rs:|; s|\$|   <- adapters name each other|"
    failed=1
  fi
done

if [ "$failed" = 0 ]; then
  echo "layers: ok"
fi
exit "$failed"
