#!/usr/bin/env bash
# f1-forbidden.sh — the F1 port-window gate (STAGE6_PLAN (b)'s table
# row: "compiler/*.ir stays F-free until the port commit is green"),
# added with the port commit, deleted at the adoption commit. Greps
# the self-hosted sources for textually-identifiable F1 fallback
# idioms and fails on any hit.
#
# The honesty clause (F1 differs from F0 here): F1 — the or-fallback
# typing + the and-chain rhs narrowing, SPEC §2.5 — adds NO new
# syntax; both ride the existing `or`/`and`/`~= nil` tokens, so a
# textual gate can only pin the canonical FALLBACK shapes:
#   * `] or ` — the index fallback (`xs[i] or 0`), the idiom the
#     corpus and the compiler's own lookup-heavy code would reach for
#     first; zero hits on the pre-adoption sources (every existing
#     `) or ` is a bool comparison in a condition).
#   * a call-result fallback `f(x) or d` is not separable from bool
#     comparisons by text (`) or name`/`) or (` fire on legal
#     pre-F1 code) — not gated; the and-chain rhs narrowing is
#     likewise invisible to text. The real guards for those are the
#     corpus agreement and the fixpoint themselves; adoption
#     re-audits the .ir sources for fallback shapes before using any.
set -u
cd "$(dirname "$0")/.."
hits=$(grep -rn "] or " compiler/ 2>/dev/null || true)
if [ -n "$hits" ]; then
  echo "f1-forbidden: or-fallback idiom found in compiler/*.ir (port window: compiler sources stay F1-free):" >&2
  printf '%s\n' "$hits" >&2
  exit 1
fi
echo "f1-forbidden: clean (no textual F1 fallback idioms in compiler/)"
