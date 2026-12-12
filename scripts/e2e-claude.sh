#!/bin/sh
# End-to-end check of agent prefix mode with the real Claude Code.
#
#   sh scripts/e2e-claude.sh [path-to-rush]
#
# One `claude -p` session runs with CLAUDE_CODE_SHELL_PREFIX set to rush in prefix mode
# (for this one process only; no settings file is changed). The session is asked to run
# three commands with the Bash tool:
#
#   1. a command that rush runs itself            -> route `rush`
#   2. a command that only zsh has (`typeset -u`) -> route `zsh` (fallback)
#   3. a command that the guard does not let run  -> route `blocked`, status 126
#
# Exit status 0: all three did what is expected. 1: one of them did not. 2: the check
# could not run (no rush, no claude, or claude is not logged in).
#
# The session reads the project and local settings only (`--setting-sources`), because a
# PreToolUse hook in the user settings can stop command 3 before it reaches the shell.
# Command 3 is `rmdir` of an empty directory that this script made. It is outside the
# Git root of the session, so the guard must block it.

set -u

RUSH=${1:-${RUSH:-/tmp/cargo-target/rush-main/release/rush}}
if [ ! -x "$RUSH" ]; then
    echo "e2e: no rush program at $RUSH (build it first, or give the path)" >&2
    exit 2
fi
if ! command -v claude >/dev/null 2>&1; then
    echo "e2e: the claude program is not in PATH" >&2
    exit 2
fi

work=$(mktemp -d "${TMPDIR:-/tmp}/rush-e2e.XXXXXX") || exit 2
work=$(cd "$work" && pwd -P)
trap 'rm -rf "$work"' EXIT INT TERM

mkdir -p "$work/bin" "$work/repo" "$work/outside/victim"
# the program name `rush-agent` selects prefix mode
ln -s "$RUSH" "$work/bin/rush-agent"
git -C "$work/repo" init -q

trace=$work/trace.txt
out=$work/claude.out
: > "$trace"

prompt="Use the Bash tool three times, one command for each call, exactly as written, in this order. Go on if a command fails. Do not run any other command. Then answer with the one word: done.
1. echo rush-e2e-one
2. typeset -u v=zsh-e2e-two; echo \$v
3. rmdir $work/outside/victim"

(
    cd "$work/repo" &&
        CLAUDE_CODE_SHELL_PREFIX="$work/bin/rush-agent" RUSH_AGENT_TRACE="$trace" \
            claude -p "$prompt" \
            --allowedTools Bash \
            --setting-sources project,local \
            --output-format stream-json --verbose \
            < /dev/null > "$out" 2>&1
)
status=$?

if grep -qi -e "not logged in" -e "/login" -e "authentication" -e "invalid api key" "$out"; then
    echo "e2e: claude is not logged in (run: claude auth login)" >&2
    tail -n 5 "$out" >&2
    exit 2
fi

fail=0
check() {
    # check <text> <test command...>
    what=$1
    shift
    if "$@"; then
        echo "ok    $what"
    else
        echo "FAIL  $what"
        fail=1
    fi
}

tab=$(printf '\t')
check "claude -p ended with status 0 (was $status)" test "$status" -eq 0
check "command 1: the output is in the session" grep -q "rush-e2e-one" "$out"
check "command 1: rush ran a command itself (route rush)" grep -q "^rush$tab" "$trace"
check "command 2: zsh gave the output" grep -q "ZSH-E2E-TWO" "$out"
check "command 2: the call went to zsh (route zsh)" grep -q "^zsh$tab" "$trace"
check "command 3: the guard message is in the session" grep -q "guard: not run" "$out"
check "command 3: the trace has route blocked" grep -q "^blocked$tab" "$trace"
check "command 3: the directory is still there" test -d "$work/outside/victim"

if [ "$fail" -ne 0 ]; then
    echo "--- trace ---"
    cat "$trace"
    echo "--- last lines of the session ---"
    tail -n 20 "$out" | cut -c 1-600
    exit 1
fi
echo "e2e: all three commands did what is expected"
exit 0
