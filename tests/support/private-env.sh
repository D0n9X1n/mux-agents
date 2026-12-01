#!/bin/sh
# The one private-env rule of the tests, for sh and for Rust (tests/support/private_env.rs reads private_env_rule from
# this file). Source it, then run a command through private_run:
#   . tests/support/private-env.sh && private_run <folder> <command...>
# The command runs with every variable private_env_rule names removed in any case (mux-agent reads them so; a trailing
# * matches any rest), a private HOME and XDG_RUNTIME_DIR under <folder> (on Windows also USERPROFILE, APPDATA and
# LOCALAPPDATA), a random HC_SESSION, and the private HOME as its folder, so it never reaches the caller's hc core,
# multiplexer, profile or state. Nothing else is cleared.
private_env_rule='HOME XDG_* USERPROFILE APPDATA LOCALAPPDATA HC_* TMUX TMUX_PANE RMUX MUX_AGENTS_STATE CLAUDE_JOB_DIR MUX_AGENTS_BIN'

# private_env_names: the names of this shell's environment that private_env_rule removes, one per line.
private_env_names() (
  set -f
  re=
  for rule in $private_env_rule; do
    case $rule in *'*') rule="${rule%\*}[A-Za-z0-9_]*" ;; esac
    re="$re${re:+|}$rule"
  done
  env | sed -n 's/^\([A-Za-z_][A-Za-z0-9_]*\)=.*/\1/p' | grep -i -E "^($re)\$" || true
)

# private_run <folder> <command...>: the rule above, then exec <command> in the private HOME.
private_run() {
  pr_dir=$1
  shift
  (umask 077 && mkdir -p "$pr_dir/home" "$pr_dir/run") || return 2
  chmod 700 "$pr_dir" "$pr_dir/home" "$pr_dir/run" || return 2
  pr_hex=$(od -An -N6 -tx1 /dev/urandom | tr -d ' \n')
  pr_names=$(private_env_names)
  (
    for pr_name in $pr_names; do unset "$pr_name"; done
    HOME="$pr_dir/home" XDG_RUNTIME_DIR="$pr_dir/run" HC_SESSION="mt-$pr_hex"
    export HOME XDG_RUNTIME_DIR HC_SESSION
    case $(uname -s) in
      MINGW* | MSYS* | CYGWIN*)
        mkdir -p "$HOME/AppData/Roaming" "$HOME/AppData/Local" || exit 2
        pr_win=$(cygpath -w "$HOME")
        USERPROFILE=$pr_win APPDATA="$pr_win\\AppData\\Roaming" LOCALAPPDATA="$pr_win\\AppData\\Local"
        export USERPROFILE APPDATA LOCALAPPDATA
        ;;
    esac
    cd "$HOME" || exit 2
    exec "$@"
  )
}
