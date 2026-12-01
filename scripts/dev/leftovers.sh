#!/bin/sh
# Lists what a test run left behind: the fixture folders named by a fixture prefix that are newer than a start marker,
# in every temp root the fixtures use (see `roots`), and the herdr-core and hc processes a fixture left running.
#   sh scripts/dev/leftovers.sh start            prints a new start marker's path (make it before the run)
#   sh scripts/dev/leftovers.sh check <marker>   prints LEFTOVER and each path, exit 1; or no-leftover, exit 0; or a
#                                                reason, exit 2, when the marker is not a regular file or a scan
#                                                fails (never a clean result); and removes the marker
#   sh scripts/dev/leftovers.sh procs            prints LEFTOVER-PROCESS and each herdr-core or hc process of this user
#                                                whose command line, HOME or an open Unix socket names a fixture folder
#                                                (exit 1), and each that cannot be read (exit 2, which wins); or
#                                                no-leftover-process, exit 0. It only reads: it never signals anything.
#                                                Not on Windows (exit 2).
#   sh scripts/dev/leftovers.sh self-test        plants a folder in every place, checks each is reported, that a clean
#                                                run is not, that a used or missing marker, an unreadable root and a bad
#                                                gate id are refused, that an entry vanishing mid-scan is no failure,
#                                                and that it removes only what it made
# With MUX_AGENTS_GATE_ID (a gate's pid) set, check and procs see only that gate's folders, `<prefix>g<id>-...`, the
# name every teardown root carries under that gate: a folder of another live gate is never this gate's leftover.
# /tmp is a link on macOS: find follows it (-H), so its folders are seen. A pattern that matches nothing never hides
# one that does: every place is searched with one find. Every temporary file comes from mktemp. LEFTOVERS_PROC names
# the Linux /proc to read (its tests point it at a fake one).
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

# Whether find's stderr $2, from a scan of root $1, says only that entries under the root vanished while it ran
# (another run removed its own folder): each line names, in BSD's words (`find: P: No such file or directory`) or GNU's
# (`find: 'P': No such file or directory`), a path P strictly under $1 that does not exist now. Anything else, the root
# itself and an entry that is still there included, is a failed scan.
vanished_only() {
    [ -n "$2" ] || return 1
    saved=$IFS
    IFS=$nl
    set -f
    for line in $2; do
        IFS=$saved
        rest=${line#find: }
        [ "$rest" != "$line" ] || { set +f; return 1; }
        path=${rest%: No such file or directory}
        [ "$path" != "$rest" ] || { set +f; return 1; }
        case $path in
        "'"*"'") path=${path#\'}; path=${path%\'} ;;
        esac
        case $path in
        "$1"/?*) ;;
        *) set +f; return 1 ;;
        esac
        if [ -e "$path" ] || [ -L "$path" ]; then
            set +f
            return 1
        fi
    done
    IFS=$saved
    set +f
    return 0
}

# Whether place $1, not a folder, is absent (skipped) rather than unreadable (a failed scan): only an `ls` that says
# no such file proves it absent.
absent() {
    said=$(LC_ALL=C ls -d "$1" 2>&1 >/dev/null) && return 1
    case $said in *"No such file or directory"*) return 0 ;; esac
    return 1
}

# The fixture folders under every place newer than the marker $1, one per line; exit 2 when a place cannot be read or
# its scan fails (its error shown), so a failed scan is never a clean result.
found() {
    marker=$1
    tag=$(gate_tag) || return 2
    # The prefixes as one find expression, word by word: -name mxb-* -o -name mxc-* ...
    set --
    for p in $prefixes; do
        if [ "$#" = 0 ]; then set -- -name "$p$tag*"; else set -- "$@" -o -name "$p$tag*"; fi
    done
    all=$(places) || return 2
    errs=$(mktemp "${TMPDIR:-/tmp}/leftovers-find.XXXXXX") || return 2
    left=''
    saved=$IFS
    IFS=$nl
    set -f
    for dir in $all; do
        IFS=$saved
        if [ ! -d "$dir" ]; then
            absent "$dir" && continue
            set +f
            rm -f "$errs"
            echo "leftovers.sh: the place $dir cannot be read, so it lists nothing" >&2
            return 2
        fi
        got=$(LC_ALL=C find -H "$dir" -maxdepth 1 -type d \( "$@" \) -newer "$marker" 2>"$errs")
        frc=$?
        said=$(cat "$errs")
        if [ "$frc" != 0 ] && ! vanished_only "$dir" "$said"; then
            set +f
            rm -f "$errs"
            echo "leftovers.sh: the scan of $dir failed, so it lists nothing: $said" >&2
            return 2
        fi
        [ -n "$got" ] && left="$left$got$nl"
    done
    IFS=$saved
    set +f
    rm -f "$errs"
    [ -n "$left" ] && printf '%s' "$left" | sort -u
    return 0
}

# What process $1 (command line $2) shows of a fixture folder matching $fix, as one report line; empty when nothing
# names one. Sets `unread` when a read of a running process failed. The order makes no difference to what is found:
# argv, HOME and the open sockets are each read; none is skipped for what another one named.
proc_report() {
    pid=$1 cmd=$2
    if printf '%s\n' "$cmd" | grep -Eq "$fix"; then
        echo "ARGV $pid: $cmd"
        return
    fi
    if [ "$os" = Linux ]; then
        if env=$(tr '\0' '\n' 2>/dev/null <"$proc/$pid/environ"); then
            home=$(printf '%s\n' "$env" | sed -n 's/^HOME=//p')
        else
            [ -d "$proc/$pid" ] && { unread=1; echo "UNREADABLE $pid (its environment): $cmd"; }
            return
        fi
    else
        if ! withenv=$(ps -wwE -p "$pid" -o command= 2>/dev/null) || [ "$withenv" = "$cmd" ]; then
            ps -p "$pid" -o pid= >/dev/null 2>&1 && { unread=1; echo "UNREADABLE $pid (its environment): $cmd"; }
            return
        fi
        home=$(printf '%s\n' "$withenv" | sed -n 's/.* HOME=\([^ ]*\).*/\1/p')
    fi
    if printf '%s\n' "$home" | grep -Eq "$fix"; then
        echo "ENV $pid HOME=$home: $cmd"
        return
    fi
    if [ "$os" = Linux ]; then
        if ! links=$(ls -l "$proc/$pid/fd" 2>/dev/null); then
            [ -d "$proc/$pid" ] && { unread=1; echo "UNREADABLE $pid (its descriptors): $cmd"; }
            return
        fi
        names=''
        for inode in $(printf '%s\n' "$links" | sed -n 's/.*socket:\[\([0-9]*\)\].*/\1/p'); do
            names="$names$(printf '%s\n' "$unix" | awk -v i="$inode" '$7 == i { $1=$2=$3=$4=$5=$6=$7=""; print }')$nl"
        done
    else
        # lsof exits 1 for a process with no Unix socket; any other failure, or a word on stderr, cannot tell.
        listing=$(lsof -n -P -a -p "$pid" -U -F n 2>"$errs")
        lrc=$?
        said=$(cat "$errs")
        if [ "$lrc" -gt 1 ] || [ -n "$said" ]; then
            ps -p "$pid" -o pid= >/dev/null 2>&1 && { unread=1; echo "UNREADABLE $pid (its sockets: lsof exit $lrc $said): $cmd"; }
            return
        fi
        names=$(printf '%s\n' "$listing" | sed -n 's/^n//p')
    fi
    held=$(printf '%s\n' "$names" | grep -E "$fix" | head -1 | sed 's/^ *//')
    [ -n "$held" ] && echo "SOCKET $pid $held: $cmd"
    return 0
}

# The herdr-core and hc processes of this user that a fixture may have left, one report line each (ARGV, ENV, SOCKET
# or UNREADABLE); exit 2 when the process table, or the Linux socket table, cannot be read, or any process could not
# be (its line still printed). Read only; nothing is ever signalled.
procs_found() {
    alt=''
    for p in $prefixes; do alt="$alt${alt:+|}$p"; done
    tag=$(gate_tag) || return 2
    fix="/($alt)${tag}[^/ ]*"
    os=$(uname -s)
    proc=${LEFTOVERS_PROC:-/proc}
    me=$(id -u) || return 2
    # Each process's executable (macOS: its path, blanks and all; Linux: its name) and its command line, each from one
    # table; a failed read of either is no clean result.
    exes=$(ps -ww -U "$me" -o pid= -o comm=) || { echo "leftovers.sh: ps could not list the processes" >&2; return 2; }
    cmds=$(ps -ww -U "$me" -o pid= -o command=) || { echo "leftovers.sh: ps could not list the processes" >&2; return 2; }
    unix=''
    if [ "$os" = Linux ]; then
        unix=$(cat "$proc/net/unix") || { echo "leftovers.sh: $proc/net/unix cannot be read" >&2; return 2; }
    fi
    errs=$(mktemp "${TMPDIR:-/tmp}/leftovers-lsof.XXXXXX") || return 2
    unread=''
    report=''
    saved=$IFS
    IFS=$nl
    set -f
    for line in $exes; do
        IFS=$saved
        line=${line#"${line%%[! ]*}"}
        pid=${line%% *}
        exe=${line#* }
        cmd=$(printf '%s\n' "$cmds" | awk -v p="$pid" '$1 == p { sub(/^ *[0-9]+ /, ""); print; exit }')
        case ${exe##*/} in
        herdr-core | hc) ;;
        *) case "$cmd" in *hc-launchd*) ;; *) continue ;; esac ;;
        esac
        got=$(proc_report "$pid" "$cmd")
        case $got in UNREADABLE*) unread=1 ;; esac
        [ -n "$got" ] && report="$report$got$nl"
    done
    IFS=$saved
    set +f
    rm -f "$errs"
    [ -n "$report" ] && printf '%s' "$report"
    [ -z "$unread" ]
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
    left=$(procs_found)
    rc=$?
    if [ -n "$left" ]; then
        echo LEFTOVER-PROCESS:
        printf '%s\n' "$left"
    fi
    [ "$rc" = 0 ] || exit 2
    [ -n "$left" ] && exit 1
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
    # Its own checks are scoped by a gate id of its own, whatever gate it runs under: a folder another run makes is
    # never one of its cases, and an inherited MUX_AGENTS_GATE_ID changes nothing.
    unset MUX_AGENTS_GATE_ID
    gid=$(od -An -N4 -tu4 /dev/urandom | tr -d ' ') || { echo "self-test: no random gate id"; exit 1; }
    other=$((gid + 1))
    # Every folder this run made, one per line: the only paths it removes, with rmdir (an empty folder only), on every
    # exit, a failed case's too. Nothing else is ever removed.
    made=''
    tidy() {
        saved=$IFS
        IFS=$nl
        set -f
        for f in $made; do
            chmod 700 "$f" 2>/dev/null
            rm -f "$f/find"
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
    # A folder that is there before every case and is not planted by one: it must survive them all.
    fresh "/tmp/mxl-g$gid-keep.XXXXXX"
    keep=$f
    survives() {
        [ -d "$keep" ] || { echo "self-test: removed $keep, a folder no case planted ($1)"; exit 1; }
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
            fresh "$place/mxl-g$gid-selftest.XXXXXX"
            planted="$planted $f"
        done
        out=$(RUNNER_TEMP=$runner MUX_AGENTS_GATE_ID=$gid sh "$self" check "$m")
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
    # Two gates' folders at once: each gate's check reports its own folder and never the other's; a run with no gate id
    # reports both.
    m=$(sh "$self" start)
    bare=$(sh "$self" start)
    sleep 1
    fresh "/tmp/mxl-g$gid-twogates.XXXXXX"
    ours=$f
    fresh "/tmp/mxl-g$other-twogates.XXXXXX"
    theirs=$f
    out=$(MUX_AGENTS_GATE_ID=$gid sh "$self" check "$m")
    rc=$?
    [ "$rc" = 1 ] || { echo "self-test: gate $gid's own folder gave exit $rc: $out"; exit 1; }
    case "$out" in *"$ours"*) ;; *) echo "self-test: gate $gid's folder $ours was not reported: $out"; exit 1 ;; esac
    case "$out" in *"$theirs"*) echo "self-test: gate $gid reported gate $other's $theirs: $out"; exit 1 ;; esac
    out=$(sh "$self" check "$bare")
    rmdir "$ours" "$theirs"
    case "$out" in *"$ours"*"$theirs"* | *"$theirs"*"$ours"*) ;; *) echo "self-test: no gate id missed a gate's folder: $out"; exit 1 ;; esac
    m=$(sh "$self" start)
    out=$(MUX_AGENTS_GATE_ID=x1 sh "$self" check "$m" 2>&1)
    rc=$?
    [ "$rc" = 2 ] || { echo "self-test: a gate id that is no pid gave exit $rc: $out"; exit 1; }
    m=$(sh "$self" start)
    out=$(MUX_AGENTS_GATE_ID=$gid sh "$self" check "$m") || { echo "self-test: a clean run was reported: $out"; exit 1; }
    [ "$out" = no-leftover ] || { echo "self-test: a clean run printed: $out"; exit 1; }
    # The marker is consumed: a second check with it cannot scan, and says so instead of reporting a clean run.
    out=$(MUX_AGENTS_GATE_ID=$gid sh "$self" check "$m" 2>&1)
    rc=$?
    [ "$rc" = 2 ] || { echo "self-test: a check with a consumed marker exited $rc: $out"; exit 1; }
    # A marker that never was: refused the same way.
    fresh "${TMPDIR:-/tmp}/leftovers-none.XXXXXX"
    out=$(MUX_AGENTS_GATE_ID=$gid sh "$self" check "$f/marker" 2>&1)
    rc=$?
    [ "$rc" = 2 ] || { echo "self-test: a check with a missing marker exited $rc: $out"; exit 1; }
    # An entry another run removes between find's listing and its stat is no failed scan; a real race cannot be made on
    # demand, so a `find` first on PATH says exactly what find says then, for that one place.
    fresh "${TMPDIR:-/tmp}/leftovers-race.XXXXXX"
    race=$f
    fakebin=$(mktemp -d "${TMPDIR:-/tmp}/leftovers-bin.XXXXXX") || { echo "self-test: no folder for the fake find"; exit 1; }
    made="$made$fakebin$nl"
    real_find=$(command -v find)
    # The fake find's own "$2" and "$@" must reach the written script unexpanded, so the format is single-quoted.
    # shellcheck disable=SC2016
    printf '#!/bin/sh\nif [ "$2" = %s ]; then echo "find: %s/mxl-g%s-vanished: No such file or directory" >&2; exit 1; fi\nexec %s "$@"\n' \
        "'$race'" "$race" "$gid" "'$real_find'" >"$fakebin/find"
    chmod 700 "$fakebin/find"
    m=$(sh "$self" start)
    out=$(PATH="$fakebin:$PATH" RUNNER_TEMP=$race MUX_AGENTS_GATE_ID=$gid sh "$self" check "$m" 2>&1)
    rc=$?
    [ "$rc" = 0 ] || { echo "self-test: an entry that vanished mid-scan failed the scan, exit $rc: $out"; exit 1; }
    # A root the scan cannot read: exit 2 with the reason, never no-leftover. Root reads every folder, so a run as
    # root cannot make one.
    fresh "${TMPDIR:-/tmp}/leftovers-unread.XXXXXX"
    unread=$f
    chmod 000 "$unread"
    if ls "$unread" >/dev/null 2>&1; then
        echo "self-test: as root every folder reads, so the unreadable-root case is not run"
    else
        m=$(sh "$self" start)
        out=$(RUNNER_TEMP=$unread MUX_AGENTS_GATE_ID=$gid sh "$self" check "$m" 2>&1)
        rc=$?
        case "$rc $out" in
        "2 "*"scan of $unread failed"*) ;;
        *) echo "self-test: a root it cannot read gave exit $rc: $out"; exit 1 ;;
        esac
    fi
    # The vanished rule itself, fed find's own words: BSD's and GNU's quoted form pass for an entry that is gone; the
    # root itself, another error, a path outside the root, an entry still there and nothing at all fail.
    vanished_only /x/T "find: /x/T/mux-agent-test-1: No such file or directory" ||
        { echo "self-test: an entry that vanished mid-scan failed the scan"; exit 1; }
    vanished_only /x/T "find: '/x/T/a': No such file or directory${nl}find: /x/T/b: No such file or directory" ||
        { echo "self-test: two vanished entries (GNU and BSD) failed the scan"; exit 1; }
    for bad in "find: /x/T: Permission denied" "find: /x/T: No such file or directory" \
        "find: '/x/T': No such file or directory" "find: /x/T/a: Permission denied" \
        "find: /x/Tother/a: No such file or directory" "find: $keep: No such file or directory" ""; do
        if vanished_only "${keep%/*}" "$bad"; then echo "self-test: find saying $bad passed as a vanished entry"; exit 1; fi
        if [ "${keep%/*}" != /x/T ] && vanished_only /x/T "$bad"; then
            echo "self-test: find saying $bad passed as a vanished entry"
            exit 1
        fi
    done
    survives end
    echo self-test ok
    ;;
*)
    echo "usage: leftovers.sh start | check <marker> | procs | self-test" >&2
    exit 2
    ;;
esac
