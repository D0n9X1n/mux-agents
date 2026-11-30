#!/bin/sh
# Lists the test fixture folders a run left behind: every folder named by a fixture prefix that is newer than a start
# marker, in every temp root the fixtures use (see `roots`).
#   sh scripts/dev/leftovers.sh start            prints a new start marker's path (make it before the run)
#   sh scripts/dev/leftovers.sh check <marker>   prints LEFTOVER and each path, exit 1; or no-leftover, exit 0; or a
#                                                reason, exit 2, when the marker is not a regular file or a scan
#                                                fails (never a clean result); and removes the marker
#   sh scripts/dev/leftovers.sh procs            prints LEFTOVER-PROCESS and each herdr-core or hc process of this user
#                                                whose command line, HOME or an open Unix socket names a fixture folder
#                                                (or that cannot be read), exit 1; or no-leftover-process, exit 0. It
#                                                only reads: it never signals anything. Not on Windows (exit 2).
#   sh scripts/dev/leftovers.sh self-test        plants a folder in every place, checks each is reported, that a clean
#                                                run is not, that a used or missing marker and an unreadable root are
#                                                refused, and that it removes only what it made
# With MUX_AGENTS_GATE_ID (a gate's pid) set, check and procs see only that gate's folders, `<prefix>g<id>-...`, the
# name every teardown root carries under that gate: a folder of another live gate is never this gate's leftover.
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

# The gate's own part of a fixture folder's name: `g<id>-` under MUX_AGENTS_GATE_ID, nothing without one; exit 2 for an
# id that is not all digits (it would scope the check to folders no fixture makes).
gate_tag() {
    id=${MUX_AGENTS_GATE_ID-}
    [ -z "${MUX_AGENTS_GATE_ID+set}" ] && return 0
    case $id in
    '' | *[!0-9]*)
        echo "leftovers.sh: MUX_AGENTS_GATE_ID $id is not a gate's pid" >&2
        return 2
        ;;
    esac
    printf 'g%s-' "$id"
}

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

# Whether find's stderr $2, from a scan of root $1, says only that entries under the root vanished while it ran (another
# run removed its own folder): each line a "No such file or directory" for a path strictly under $1. Anything else,
# the root itself included, is a failed scan.
vanished_only() {
    [ -n "$2" ] || return 1
    printf '%s\n' "$2" | while IFS= read -r line; do
        case $line in
        "find: $1/"*": No such file or directory") ;;
        *) exit 1 ;;
        esac
    done
}

# The fixture folders under every place newer than the marker $1, one per line; exit 2 when a scan of a place that
# exists fails (its error shown), so a failed scan is never a clean result.
found() {
    marker=$1
    tag=$(gate_tag) || return 2
    # The prefixes as one find expression, word by word: -name mxb-* -o -name mxc-* ...
    set --
    for p in $prefixes; do
        if [ "$#" = 0 ]; then set -- -name "$p$tag*"; else set -- "$@" -o -name "$p$tag*"; fi
    done
    all=$(places) || return 2
    left=''
    saved=$IFS
    IFS=$nl
    set -f
    for dir in $all; do
        IFS=$saved
        [ -d "$dir" ] || continue
        errs="${TMPDIR:-/tmp}/leftovers-find.$$"
        got=$(find -H "$dir" -maxdepth 1 -type d \( "$@" \) -newer "$marker" 2>"$errs")
        frc=$?
        said=$(cat "$errs")
        rm -f "$errs"
        if [ "$frc" != 0 ] && ! vanished_only "$dir" "$said"; then
            set +f
            echo "leftovers.sh: the scan of $dir failed, so it lists nothing: $said" >&2
            return 2
        fi
        [ -n "$got" ] && left="$left$got$nl"
    done
    IFS=$saved
    set +f
    [ -n "$left" ] && printf '%s' "$left" | sort -u
    return 0
}

# The herdr-core and hc processes of this user that a fixture may have left, one line each: ARGV, ENV (its HOME),
# SOCKET (a Unix socket it holds open) or UNREADABLE (what could not be read: reported, never skipped), with its pid
# and command line. Read from the process table only; nothing is ever signalled.
procs_found() {
    alt=''
    for p in $prefixes; do alt="$alt${alt:+|}$p"; done
    tag=$(gate_tag) || return 2
    fix="/($alt)${tag}[^/ ]*"
    os=$(uname -s)
    ps -ww -U "$(id -u)" -o pid= -o command= | while read -r pid cmd; do
        prog=${cmd%% *}
        prog=${prog##*/}
        case "$prog" in
        herdr-core | hc) ;;
        *) case "$cmd" in *hc-launchd*) ;; *) continue ;; esac ;;
        esac
        if printf '%s\n' "$cmd" | grep -Eq "$fix"; then
            echo "ARGV $pid: $cmd"
            continue
        fi
        # Under a gate: a process whose command line names another gate's fixture folder (and none of this gate's,
        # tested just above) is that gate's, so it is skipped before its environment is read. One that names no
        # fixture folder at all is still read, and reported when it cannot be.
        if [ -n "$tag" ] && printf '%s\n' "$cmd" | grep -Eq "/($alt)g[0-9]+-"; then
            continue
        fi
        if [ "$os" = Linux ]; then
            if env=$(tr '\0' '\n' <"/proc/$pid/environ" 2>/dev/null); then
                home=$(printf '%s\n' "$env" | sed -n 's/^HOME=//p')
            else
                [ -d "/proc/$pid" ] && echo "UNREADABLE $pid (its environment): $cmd"
                continue
            fi
        else
            withenv=$(ps -wwE -p "$pid" -o command= 2>/dev/null) || continue
            if [ "$withenv" = "$cmd" ]; then
                echo "UNREADABLE $pid (its environment): $cmd"
                continue
            fi
            home=$(printf '%s\n' "$withenv" | sed -n 's/.* HOME=\([^ ]*\).*/\1/p')
        fi
        if printf '%s\n' "$home" | grep -Eq "$fix"; then
            echo "ENV $pid HOME=$home: $cmd"
            continue
        fi
        if [ "$os" = Linux ]; then
            links=$(ls -l "/proc/$pid/fd" 2>/dev/null) || {
                [ -d "/proc/$pid" ] && echo "UNREADABLE $pid (its descriptors): $cmd"
                continue
            }
            names=''
            for inode in $(printf '%s\n' "$links" | sed -n 's/.*socket:\[\([0-9]*\)\].*/\1/p'); do
                names="$names$(awk -v i="$inode" '$7 == i { $1=$2=$3=$4=$5=$6=$7=""; print }' /proc/net/unix)$nl"
            done
        else
            # lsof exits 1 for a process with no Unix socket; any other failure, or a word on stderr, cannot tell.
            listing=$(lsof -n -P -a -p "$pid" -U -F n 2>"${TMPDIR:-/tmp}/leftovers-lsof.$$")
            lrc=$?
            said=$(cat "${TMPDIR:-/tmp}/leftovers-lsof.$$")
            rm -f "${TMPDIR:-/tmp}/leftovers-lsof.$$"
            if [ "$lrc" -gt 1 ] || [ -n "$said" ]; then
                running=$(ps -p "$pid" -o pid= 2>/dev/null)
                [ -n "$running" ] && echo "UNREADABLE $pid (its sockets: lsof exit $lrc $said): $cmd"
                continue
            fi
            names=$(printf '%s\n' "$listing" | sed -n 's/^n//p')
        fi
        held=$(printf '%s\n' "$names" | grep -E "$fix" | head -1 | sed 's/^ *//')
        [ -n "$held" ] && echo "SOCKET $pid $held: $cmd"
    done
}

case "${1:-}" in
procs)
    case $(uname -s) in
    Linux | Darwin) ;;
    *)
        echo "leftovers.sh: procs reads the process table on Linux and macOS only" >&2
        exit 2
        ;;
    esac
    left=$(procs_found) || exit 2
    if [ -n "$left" ]; then
        echo LEFTOVER-PROCESS:
        printf '%s\n' "$left"
        exit 1
    fi
    echo no-leftover-process
    ;;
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
    # Two gates' folders at once: each gate's check reports its own folder and never the other's.
    m=$(sh "$self" start)
    sleep 1
    fresh "/tmp/mxl-g111-leftovers-selftest.XXXXXX"
    ours=$f
    fresh "/tmp/mxl-g222-leftovers-selftest.XXXXXX"
    theirs=$f
    out=$(MUX_AGENTS_GATE_ID=111 sh "$self" check "$m")
    rc=$?
    rmdir "$ours" "$theirs"
    [ "$rc" = 1 ] || { echo "self-test: gate 111's own folder gave exit $rc: $out"; exit 1; }
    case "$out" in *"$ours"*) ;; *) echo "self-test: gate 111's folder $ours was not reported: $out"; exit 1 ;; esac
    case "$out" in *"$theirs"*) echo "self-test: gate 111 reported gate 222's $theirs: $out"; exit 1 ;; esac
    m=$(sh "$self" start)
    out=$(MUX_AGENTS_GATE_ID=x1 sh "$self" check "$m" 2>&1)
    rc=$?
    [ "$rc" = 2 ] || { echo "self-test: a gate id that is no pid gave exit $rc: $out"; exit 1; }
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
    # The process check (Linux and macOS): a herdr-core whose command line names a fixture path, and one whose HOME is a
    # fixture folder (its command line names none). Both are reported; once each has ended by itself (nothing is ever
    # signalled), neither is.
    case $(uname -s) in
    Linux | Darwin)
        fresh "/tmp/mxl-g111-leftovers-selftest.XXXXXX"
        home=$f
        fresh "/tmp/mxl-g222-leftovers-selftest.XXXXXX"
        other=$f
        bash -c 'exec -a "herdr-core hold --socket $0/h.sock" sleep 4' "$home" &
        namer=$!
        HOME=$home bash -c 'exec -a herdr-core sleep 4' &
        core=$!
        bash -c 'exec -a "herdr-core hold --socket $0/h.sock" sleep 4' "$other" &
        stranger=$!
        sleep 1
        out=$(MUX_AGENTS_GATE_ID=111 sh "$self" procs)
        rc=$?
        case "$out" in *"ARGV $namer:"*) ;; *) echo "self-test: a core naming $home was not reported: $out"; exit 1 ;; esac
        # The HOME-only case. Linux reads /proc/<pid>/environ, so it must be ENV: this is the case that proves the
        # HOME match, and the Linux integration job runs it. macOS `ps -E` shows no environment for this renamed
        # /bin/sleep (a platform binary), so the check reports it UNREADABLE, which still fails closed. The gap: on
        # macOS the HOME match itself is never exercised here.
        case "$(uname -s) $out" in
        "Linux "*"ENV $core "*) ;;
        "Darwin "*"ENV $core "* | "Darwin "*"UNREADABLE $core "*) ;;
        *) echo "self-test: a core whose HOME is $home was not reported: $out"; exit 1 ;;
        esac
        case "$out" in *" $stranger:"*) echo "self-test: gate 111 reported gate 222's process: $out"; exit 1 ;; esac
        [ "$rc" = 1 ] || { echo "self-test: procs exited $rc with leftovers: $out"; exit 1; }
        wait "$namer" "$core" "$stranger"
        out=$(MUX_AGENTS_GATE_ID=111 sh "$self" procs)
        case "$out" in
        *" $namer:"* | *" $core "*) echo "self-test: an ended process was reported: $out"; exit 1 ;;
        esac
        ;;
    *) echo "self-test: procs runs on Linux and macOS only, so its case is not run here" ;;
    esac
    # An entry removed between find's listing and its stat is no failure; anything else on find's stderr is. A real
    # race cannot be made on demand, so the rule is fed find's own words.
    vanished_only /x/T "find: /x/T/mux-agent-test-1: No such file or directory" ||
        { echo "self-test: an entry that vanished mid-scan failed the scan"; exit 1; }
    vanished_only /x/T "find: /x/T/a: No such file or directory${nl}find: /x/T/b: No such file or directory" ||
        { echo "self-test: two vanished entries failed the scan"; exit 1; }
    for bad in "find: /x/T: Permission denied" "find: /x/T: No such file or directory" \
        "find: /x/T/a: Permission denied" "find: /x/Tother/a: No such file or directory" ""; do
        if vanished_only /x/T "$bad"; then echo "self-test: find saying $bad passed as a vanished entry"; exit 1; fi
    done
    survives end
    echo self-test ok
    ;;
*)
    echo "usage: leftovers.sh start | check <marker> | procs | self-test" >&2
    exit 2
    ;;
esac
