#!/usr/bin/env bash
# One entry point for "is this change OK?": the Crew Task Runner runs it after
# every agent step (taskrunner.test_command), and agents' work must pass it.
# The CI workflow runs the same script. Owner-only: agents must not edit it.
#
# cargo fmt --check is not here yet: main is not formatted. Add it after one
# owner commit that runs `cargo fmt --all`.
set -euo pipefail
cd "$(dirname "$0")/.."

step() { echo; echo "==> $*"; }

step "cargo clippy"
cargo clippy --locked --all-targets -q -- -D warnings

step "cargo test"
cargo test --locked -q

if [[ ! -d frontend/node_modules ]] || [[ frontend/package-lock.json -nt frontend/node_modules ]]; then
  step "npm ci"
  npm --prefix frontend ci --no-audit --no-fund
fi

step "frontend tests"
npm --prefix frontend test

# Built into a scratch folder: a check must leave the worktree as it found it.
step "frontend build"
out="$(mktemp -d)"
trap 'rm -rf "$out"' EXIT
npm --prefix frontend run build -- --outDir "$out" --emptyOutDir --logLevel warn

echo
echo "All checks passed."
