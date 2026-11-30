#!/bin/sh
# Lists the test fixture folders a run left behind: every folder named by a fixture prefix that is newer than a start
# marker, in every temp root the fixtures use (see `roots`).
#   sh scripts/dev/leftovers.sh start            prints a new start marker's path (make it before the run)
#   sh scripts/dev/leftovers.sh check <marker>   prints LEFTOVER and each path, exit 1; or no-leftover, exit 0; or a
#                                                reason, exit 2, when the marker is not a regular file or a scan
#                                                fails (never a clean result); and removes the marker
#   sh scripts/dev/leftovers.sh self-test        plants a folder in every place, checks each is reported, that a clean
#                                                run is not, that a used or missing marker and an unreadable root are
#                                                refused, and that it removes only what it made
# /tmp is a link on macOS: find follows it (-H), so its folders are seen. A pattern that matches nothing never hides
# one that does: every place is searched with one find.
set -u

# The two lists, each the one source of truth: tests/repo.rs reads both lines and fails when a fixture in src/ or
# tests/ names a folder by a prefix missing from `prefixes`, or makes it under a root missing from `roots`.
# The fixture folder prefixes.
prefixes='mxb- mxc- mxe- mxf- mxg- mxh- mxit- mxk- mxl- mxm- mxo- mxr- mxs- mxt- mxu- mxv-'
# The temp roots the fixtures make those folders under: /tmp; temp_dir, std::env::temp_dir (TMPDIR; on macOS with
# TMPDIR unset, the user temp folder getconf names; TMP or TEMP on Windows); RUNNER_TEMP, where CI points TMP and TEMP
# on Windows.
roots='/tmp temp_dir RUNNER_TEMP'
nl='
'

# The places `roots` names, one per line; exit 2 for a root with no place here.
places() {
    for root in $roots; do
        case $root in
        /tmp) printf '%s\n' /tmp ;;
        temp_dir)
            d=$(getconf DARWIN_USER_TEMP_DIR 2>/dev/null) || d=''
            for t in "${TMPDIR:-}" "$d" "${TMP:-}" "${TEMP:-}"; do
                [ -n "$t" ] && printf '%s\n' "${t%/}"
            done
            ;;
        RUNNER_TEMP) [ -n "${RUNNER_TEMP:-}" ] && printf '%s\n' "${RUNNER_TEMP%/}" ;;
        *)
            echo "leftovers.sh: the root $root has no place" >&2
            return 2
            ;;
        esac
    done
    return 0
}

# The fixture folders under every place newer than the marker $1, one per line; exit 2 when a scan of a place that
# exists fails (its error shown), so a failed scan is never a clean result.
found() {
    marker=$1
    # The prefixes as one find expression, word by word: -name mxb-* -o -name mxc-* ...
    set --
    for p in $prefixes; do
        if [ "$#" = 0 ]; then set -- -name "$p*"; else set -- "$@" -o -name "$p*"; fi
    done
    all=$(places) || return 2
    left=''
    saved=$IFS
    IFS=$nl
    set -f
    for dir in $all; do
        IFS=$saved
        [ -d "$dir" ] || continue
        got=$(find -H "$dir" -maxdepth 1 -type d \( "$@" \) -newer "$marker") || {
            set +f
            echo "leftovers.sh: the scan of $dir failed, so it lists nothing" >&2
            return 2
        }
        [ -n "$got" ] && left="$left$got$nl"
    done
    IFS=$saved
    set +f
    [ -n "$left" ] && printf '%s' "$left" | sort -u
    return 0
}

case "${1:-}" in
start)
    mktemp "${TMPDIR:-/tmp}/leftovers-start.XXXXXX"
    ;;
check)
    marker=${2:?usage: leftovers.sh check <marker>}
    if [ ! -f "$marker" ]; then
        echo "leftovers.sh: the marker $marker is not a regular file (missing, or used by a check already): no scan" >&2
        exit 2
    fi
    left=$(found "$marker")
    rc=$?
    rm -f "$marker"
    [ "$rc" = 0 ] || exit 2
    if [ -n "$left" ]; then
        echo LEFTOVER:
        printf '%s\n' "$left"
        exit 1
    fi
    echo no-leftover
    ;;
self-test)
    self=$0
    # Every folder this run made, one per line: the only paths it removes, with rmdir (an empty folder only), on every
    # exit, a failed case's too. Nothing else is ever removed.
    made=''
    tidy() {
        saved=$IFS
        IFS=$nl
        set -f
        for f in $made; do
            chmod 700 "$f" 2>/dev/null
            rmdir "$f" 2>/dev/null
        done
        IFS=$saved
        set +f
    }
    trap tidy EXIT
    fresh() { # a new folder of this run, from the template $1: only mktemp -d names it
        f=$(mktemp -d "$1") || { echo "self-test: no folder from $1"; exit 1; }
        made="$made$f$nl"
    }
    # A folder of the old fixed self-test name that is there before the run, as another run may have left it: not
    # the self-test's to remove, so it must survive every case. Made here only if absent, so nothing that was there
    # before is touched; and removed at the end, as one this run made.
    keep="/tmp/mxl-leftovers-selftest-$$"
    mkdir "$keep" || { echo "self-test: $keep exists already"; exit 1; }
    made="$made$keep$nl"
    survives() {
        [ -d "$keep" ] || { echo "self-test: removed $keep, a folder it did not make ($1)"; exit 1; }
    }
    fresh "${TMPDIR:-/tmp}/leftovers-runner.XXXXXX"
    runner=$f
    # Each run plants one fresh folder in every distinct place the check scans, as that environment sets it: as is with
    # a RUNNER_TEMP, then with TMPDIR unset (on macOS std's temp_dir is then the getconf folder).
    for run in as-is no-tmpdir; do
        if [ "$run" = no-tmpdir ]; then unset TMPDIR; fi
        m=$(sh "$self" start)
        sleep 1
        planted=''
        # The places, named here and not by `places`, so a root `places` misses is a failure: /tmp, RUNNER_TEMP, and
        # std's temp_dir (TMPDIR, or the getconf folder on macOS when TMPDIR is unset).
        roots="/tmp$nl$runner"
        if [ -n "${TMPDIR:-}" ]; then
            roots="$roots$nl${TMPDIR%/}"
        elif d=$(getconf DARWIN_USER_TEMP_DIR 2>/dev/null) && [ -n "$d" ]; then
            roots="$roots$nl${d%/}"
        fi
        for place in $(printf '%s\n' "$roots" | sort -u); do
            fresh "$place/mxl-leftovers-selftest.XXXXXX"
            planted="$planted $f"
        done
        out=$(RUNNER_TEMP=$runner sh "$self" check "$m")
        rc=$?
        # shellcheck disable=SC2086 # the planted paths, made by mktemp without blanks
        rmdir $planted
        survives "$run"
        [ "$rc" = 1 ] || { echo "self-test: wrong exit $rc for a leftover ($run): $out"; exit 1; }
        for p in $planted; do
            case "$out" in
            *"$p"*) ;;
            *) echo "self-test: a folder planted at $p was not reported ($run): $out"; exit 1 ;;
            esac
        done
    done
    m=$(sh "$self" start)
    out=$(sh "$self" check "$m") || { echo "self-test: a clean run was reported: $out"; exit 1; }
    [ "$out" = no-leftover ] || { echo "self-test: a clean run printed: $out"; exit 1; }
    # The marker is consumed: a second check with it cannot scan, and says so instead of reporting a clean run.
    out=$(sh "$self" check "$m" 2>&1)
    rc=$?
    [ "$rc" = 2 ] || { echo "self-test: a check with a consumed marker exited $rc: $out"; exit 1; }
    # A marker that never was: refused the same way.
    fresh "${TMPDIR:-/tmp}/leftovers-none.XXXXXX"
    out=$(sh "$self" check "$f/marker" 2>&1)
    rc=$?
    [ "$rc" = 2 ] || { echo "self-test: a check with a missing marker exited $rc: $out"; exit 1; }
    # A root the scan cannot read: exit 2 with the reason, never no-leftover. Root reads every folder, so a run as
    # root cannot make one.
    fresh "${TMPDIR:-/tmp}/leftovers-unread.XXXXXX"
    unread=$f
    chmod 000 "$unread"
    if ls "$unread" >/dev/null 2>&1; then
        echo "self-test: as root every folder reads, so the unreadable-root case is not run"
    else
        m=$(sh "$self" start)
        out=$(RUNNER_TEMP=$unread sh "$self" check "$m" 2>&1)
        rc=$?
        case "$rc $out" in
        "2 "*"scan of $unread failed"*) ;;
        *) echo "self-test: a root it cannot read gave exit $rc: $out"; exit 1 ;;
        esac
    fi
    survives end
    echo self-test ok
    ;;
*)
    echo "usage: leftovers.sh start | check <marker> | self-test" >&2
    exit 2
    ;;
esac
