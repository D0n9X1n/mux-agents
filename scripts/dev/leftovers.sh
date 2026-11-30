#!/bin/sh
# Lists the test fixture folders a run left behind: every folder named by a fixture prefix (mxb-, mxc-, mxh-, mxit-,
# mxk-, mxl-, mxr-) that is newer than a start marker, in /tmp and in the temp folder ($TMPDIR, std's temp_dir).
#   sh scripts/dev/leftovers.sh start            prints a new start marker's path (make it before the run)
#   sh scripts/dev/leftovers.sh check <marker>   prints LEFTOVER and each path, exit 1; or no-leftover, exit 0;
#                                                and removes the marker
#   sh scripts/dev/leftovers.sh self-test        plants a folder, checks it is reported, then that a clean run is not
# /tmp is a link on macOS: find follows it (-H), so its folders are seen. A pattern that matches nothing never hides
# one that does: every place is searched with one find.
set -u

prefixes='mxb- mxc- mxh- mxit- mxk- mxl- mxr-'

places() {
    printf '%s\n' /tmp
    t=${TMPDIR:-}
    [ -n "$t" ] && [ -d "$t" ] && printf '%s\n' "${t%/}"
}

found() {
    marker=$1
    names=''
    for p in $prefixes; do
        if [ -z "$names" ]; then names="-name $p*"; else names="$names -o -name $p*"; fi
    done
    places | sort -u | while IFS= read -r dir; do
        # shellcheck disable=SC2086 # the names are one find expression, split on purpose (no globbing: set -f)
        (set -f; find -H "$dir" -maxdepth 1 -type d \( $names \) -newer "$marker" 2>/dev/null)
    done | sort -u
}

case "${1:-}" in
start)
    mktemp "${TMPDIR:-/tmp}/leftovers-start.XXXXXX"
    ;;
check)
    marker=${2:?usage: leftovers.sh check <marker>}
    left=$(found "$marker")
    rm -f "$marker"
    if [ -n "$left" ]; then
        echo LEFTOVER:
        printf '%s\n' "$left"
        exit 1
    fi
    echo no-leftover
    ;;
self-test)
    self=$0
    for place in /tmp "${TMPDIR:-/tmp}"; do
        m=$(sh "$self" start)
        sleep 1
        planted="${place%/}/mxl-leftovers-selftest-$$"
        mkdir "$planted"
        out=$(sh "$self" check "$m")
        rc=$?
        rmdir "$planted"
        case "$out" in
        *"mxl-leftovers-selftest-$$"*) [ "$rc" = 1 ] || { echo "self-test: wrong exit $rc for a leftover"; exit 1; } ;;
        *) echo "self-test: a folder planted in $place was not reported: $out"; exit 1 ;;
        esac
    done
    m=$(sh "$self" start)
    out=$(sh "$self" check "$m") || { echo "self-test: a clean run was reported: $out"; exit 1; }
    [ "$out" = no-leftover ] || { echo "self-test: a clean run printed: $out"; exit 1; }
    echo self-test ok
    ;;
*)
    echo "usage: leftovers.sh start | check <marker> | self-test" >&2
    exit 2
    ;;
esac
