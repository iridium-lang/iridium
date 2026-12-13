#!/bin/sh
# f0-forbidden.sh — the Stage 6 F0 forbidden-syntax gate (protocol
# (b): compiler/*.ir stays F0-free until the adoption commit).
# Added in the port commit; DELETED in the adoption commit.
#
#   - multi-line if conditions: an operator-leading continuation
#     line (and/or/is followed by whitespace, comparisons, .. —
#     none can legally START a
#     statement, so any hit is F0 usage) or `then` on its own line
#   - tonumber(s, base): a two-argument tonumber call
#   - module-local namespacing has NO syntax to forbid (the renamer
#     applies automatically); the adoption commit re-audits module
#     locals instead.
#
# The ci.yml quick-tests line that runs it:
#   - name: F0 forbidden-syntax gate (port window)
#     run: sh scripts/f0-forbidden.sh
set -u
cd "$(dirname "$0")/.."
status=0
if rg -n '^[[:space:]]*then[[:space:]]*$' compiler/; then
    echo "::error::F0 syntax in compiler/: 'then' on its own line (multi-line if condition)" >&2
    status=1
fi
if rg -n '^[[:space:]]*(and[[:space:]]|or[[:space:]]|is[[:space:]]|==|~=|<=|>=|\.\.)' compiler/; then
    echo "::error::F0 syntax in compiler/: operator-leading continuation line (multi-line if condition)" >&2
    status=1
fi
if rg -n '\btonumber\([^()]*,' compiler/; then
    echo "::error::F0 syntax in compiler/: tonumber(s, base) - the two-argument form" >&2
    status=1
fi
if [ "$status" -eq 0 ]; then
    echo "f0-forbidden: compiler/*.ir is F0-free (multi-line ifs, tonumber base form)"
fi
exit "$status"
