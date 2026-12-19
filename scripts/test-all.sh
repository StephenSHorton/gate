#!/usr/bin/env bash
# Runs gate's test binaries side by side: builds them once (`cargo test --no-run`), then runs
# each binary (lib unit tests, bin unit tests, every tests/*.rs file) as its own process, at most
# -j at a time, each with at most -t test threads, and prints a summary. Exits 1 if any failed.
#
#   scripts/test-all.sh                  every binary, -j 3, -t 4
#   scripts/test-all.sh -j 2 skill runner    only these binaries (lib = the library's unit tests)
#   scripts/test-all.sh -- some_test_name    passes the rest to every binary (a name filter)
#
# The full suite is for a release, alone on the PC (CLAUDE.md "Checks"). Its build makes the
# fake Studio/r-engine/viewer examples too; a test file run by itself (`cargo test [--release]
# --test studios`) doesn't: `cargo build [--release] --examples` first. Logs stay in the
# folder it prints. GATE_TIME_SCALE (default 10 in the test files) stretches the tests' and
# gate's safety timeouts on a busy PC; see docs/design/test-speed.md.
set -u

jobs=3
threads=4
only=()
pass=()
while [ $# -gt 0 ]; do
    case "$1" in
        -j) jobs="$2"; shift 2 ;;
        -j*) jobs="${1#-j}"; shift ;;
        -t) threads="$2"; shift 2 ;;
        -t*) threads="${1#-t}"; shift ;;
        -h|--help) sed -n '2,14p' "$0"; exit 0 ;;
        --) shift; pass=("$@"); break ;;
        *) only+=("$1"); shift ;;
    esac
done

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root" || exit 1
logs="$(mktemp -d "${TMPDIR:-/tmp}/gate-test-all.XXXXXX")"

echo "building the test binaries..."
if ! cargo test --no-run --message-format=json >"$logs/build.json" 2>"$logs/build.err"; then
    cat "$logs/build.err"
    echo "test-all: the build failed (log: $logs/build.err)"
    exit 1
fi

# One "<label> <executable>" per test binary, from cargo's own list (never a glob of
# target/debug/deps, which keeps stale builds). Windows paths come JSON-escaped (C:\\x).
list="$logs/binaries.txt"
grep '"executable":"' "$logs/build.json" | grep '"profile":{[^}]*"test":true' | while IFS= read -r line; do
    exe="$(printf '%s' "$line" | sed -n 's/.*"executable":"\([^"]*\)".*/\1/p' | sed 's/\\\\/\//g')"
    name="$(printf '%s' "$line" | sed -n 's/.*"target":{[^}]*"name":"\([^"]*\)".*/\1/p')"
    kind="$(printf '%s' "$line" | sed -n 's/.*"target":{"kind":\["\([a-z-]*\)".*/\1/p')"
    case "$kind" in
        lib) label=lib ;;
        bin) label="bin-$name" ;;
        *) label="$name" ;;
    esac
    [ -n "$exe" ] && echo "$label $exe"
done >"$list"

if [ ${#only[@]} -gt 0 ]; then
    : >"$list.only"
    for o in "${only[@]}"; do
        if ! grep "^$o " "$list" >>"$list.only"; then
            echo "test-all: no test binary named $o (have: $(cut -d' ' -f1 "$list" | tr '\n' ' '))"
            exit 1
        fi
    done
    mv "$list.only" "$list"
fi
total=$(wc -l <"$list" | tr -d ' ')
echo "running $total binaries, $jobs at a time, $threads test threads each; logs in $logs"

run_one() {
    local label="$1" exe="$2"
    local start end rc
    start=$(date +%s)
    "$exe" --test-threads "$threads" ${pass[@]+"${pass[@]}"} >"$logs/$label.log" 2>&1
    rc=$?
    end=$(date +%s)
    echo "$rc $((end - start))" >"$logs/$label.done"
    printf '%-14s %s in %ss\n' "$label" "$([ "$rc" = 0 ] && echo ok || echo FAILED)" "$((end - start))"
}

started=$(date +%s)
while read -r label exe; do
    while [ "$(jobs -rp | wc -l)" -ge "$jobs" ]; do
        sleep 1
    done
    run_one "$label" "$exe" &
done <"$list"
wait

echo
echo "summary ($(( $(date +%s) - started ))s):"
failed=0
while read -r label exe; do
    result="$(grep -h '^test result:' "$logs/$label.log" | tail -1)"
    read -r rc secs <"$logs/$label.done" 2>/dev/null || { rc=1; secs=?; }
    if [ "$rc" != 0 ]; then
        failed=$((failed + 1))
        printf '  FAILED %-14s %5ss  %s\n' "$label" "$secs" "${result:-no result (crashed?)}"
        grep -E '^test .* FAILED$|^---- .* stdout ----$' "$logs/$label.log" | sed 's/^/      /'
    else
        printf '  ok     %-14s %5ss  %s\n' "$label" "$secs" "$result"
    fi
done <"$list"
if [ "$failed" -gt 0 ]; then
    echo "test-all: $failed of $total binaries failed (logs: $logs)"
    exit 1
fi
echo "test-all: all $total binaries passed"
