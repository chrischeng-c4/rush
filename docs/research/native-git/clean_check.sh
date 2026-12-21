#!/bin/sh
# Reproduce the native clean-check misses (#189) in throwaway repos.
# Usage: sh clean_check.sh /path/to/rush [WORKDIR]
# Everything is created below a new directory; no global config, daemon or repo of
# the user is touched. GIT may point to another official git.
set -eu
RUSH=$1
GIT=${GIT:-$(command -v git)}
W=$(mktemp -d "${2:-${TMPDIR:-/tmp}}/clean-check.XXXXXX")
W=$(cd "$W" && pwd -P)
mkdir "$W/home" "$W/daemon"
printf '[user]\n\tname = t\n\temail = t@example.invalid\n' > "$W/home/.gitconfig"

run() {
    env -i HOME="$W/home" PATH="$(dirname "$GIT"):/usr/bin:/bin" GIT_CONFIG_NOSYSTEM=1 \
        RUSH_DAEMON_DIR="$W/daemon" RUSH_TOOL_STRICT=1 "$@"
}
g() { run git "$@"; }
r() { echo "\$ rush -c '$1'"; run "$RUSH" -c "$1" && echo "[exit 0]" || echo "[exit $?]"; }

setup() {
    g init -q -b main "$1"
    cd "$1"
    echo aaaa > f
    g add f
    g commit -qm a
    g switch -qc other
    echo cccc > f
    g commit -qam c
    g switch -q main
}
# Change the content, keep the size, restore the mtime.
tamper() {
    sleep 1
    g update-index --really-refresh >/dev/null
    sleep 1
    touch -r f "$W/ref"
    echo "$1" > f
    touch -r "$W/ref" f
}

echo "== (a) no ctime comparison: switch"
setup "$W/a"
tamper bbbb
echo "official git status:"; g status --short
r "git status --short"
r "git switch other"
echo "content of f afterwards (was bbbb, uncommitted): $(cat f)"

echo "== (a) no ctime comparison: worktree remove"
setup "$W/b"
g worktree add -q "$W/wt" other
cd "$W/wt"
tamper dddd
cd "$W/b"
echo "official git worktree remove:"; g worktree remove "$W/wt" || true
r "git worktree remove $W/wt"
if [ -d "$W/wt" ]; then echo "worktree still there"; else echo "worktree and the uncommitted change are GONE"; fi

echo "== (b) no racy check (entry mtime not older than the index; ctime ignored)"
stamp() { python3 -c "import os;os.utime('f',ns=(1893456000123456789,)*2)"; }
g init -q -b main "$W/c"
cd "$W/c"
g config core.trustctime false
echo aaaa > f; stamp; g add f; g commit -qm a
echo bbbb > f; stamp
cp .git/index "$W/index.saved"
r "git status --short"
cp "$W/index.saved" .git/index
echo "official git status:"; g status --short

echo "work directory: $W"
