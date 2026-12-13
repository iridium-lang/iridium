#!/usr/bin/env bash
# Iridium benchmark harness (Phase 8): runs benchmarks/*.ir on all
# three execution tiers, times them, and cross-checks the outputs.
#
#   ./scripts/bench.sh [--quick]
#
# --quick: 1 run per benchmark (smoke), otherwise 3 runs and median.
set -u
cd "$(dirname "$0")/.."
IR=./target/release/ir
if [ ! -x "$IR" ]; then IR=./target/debug/ir; fi
QUICK=0
[ "${1:-}" = "--quick" ] && QUICK=1
RUNS=$((QUICK == 1 ? 1 : 3))

# the benchmarks need the interpreter budget: pass --time? No — the
# step budget is internal; benchmarks sized to fit it.
total_fail=0
printf "%-14s %10s %10s %10s  %s\n" "benchmark" "tree" "mir" "native" "outputs"
printf "%-14s %10s %10s %10s  %s\n" "--------" "----" "---" "------" "-------"
for f in benchmarks/*.ir; do
    name=$(basename "$f" .ir)
    declare -a outs=()
    for tier in tree mir native; do
        # median of RUNS
        best=""
        match=1
        for _ in $(seq $RUNS); do
            if [ "$tier" = "native" ]; then
                out=$(mktemp /tmp/irr_bench_XXXX)
                "$IR" build "$f" -o "$out" >/dev/null 2>&1 || { echo "BUILD FAIL $f"; total_fail=1; continue; }
                start=$(date +%s%N)
                v=$("$out" 2>&1 | tail -1)
                end=$(date +%s%N)
                rm -f "$out"
            else
                start=$(date +%s%N)
                v=$("$IR" run "$f" --backend=$tier 2>&1 | tail -1)
                end=$(date +%s%N)
            fi
            ms=$(( (end - start) / 1000000 ))
            if [ -z "$best" ] || [ "$ms" -lt "$best" ]; then best=$ms; fi
            if [ "$v" != "${outs[0]:-}" ] && [ ${#outs[@]} -gt 0 ]; then match=0; fi
        done
        outs+=("$v")
        eval "t_$tier=$best"
    done
    # outputs identical across tiers?
    same="OK"
    for o in "${outs[@]:1}"; do
        [ "$o" != "${outs[0]}" ] && same="MISMATCH($o)"
    done
    [ "$same" != "OK" ] && total_fail=1
    printf "%-14s %9sms %9sms %9sms  %s [%s]\n" "$name" "$t_tree" "$t_mir" "$t_native" "$same" "${outs[0]}"
done
exit $total_fail
