#!/bin/sh
# Check whether a Claude Code zsh snapshot's `function grep` matches a verified
# entry in rush's KNOWN_GREP_VERSIONS.
#
# Usage:
#   scripts/check-claude-snapshot.sh [snapshot-path]
#
# Without arguments, locates the latest ~/.claude/shell-snapshots/snapshot-zsh-*.sh.
# Exits 0 on `known`, 1 on `not known` (with README upgrade steps), 2 on error.

set -u

usage() {
    echo "usage: $0 [snapshot-path]" >&2
}

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
    usage
    exit 0
fi

if [ "$#" -gt 1 ]; then
    usage
    exit 2
fi

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd -P)

find_rush() {
    if [ -n "${RUSH:-}" ] && [ -x "$RUSH" ]; then
        printf '%s\n' "$RUSH"
        return 0
    fi
    if command -v rush >/dev/null 2>&1; then
        command -v rush
        return 0
    fi
    for cand in \
        "/tmp/cargo-target/rush/rollout-008/debug/rush" \
        "/tmp/cargo-target/rush/rollout-008/release/rush" \
        "/tmp/cargo-target/rush-main/release/rush" \
        "/tmp/cargo-target/rush-main/debug/rush" \
        "$REPO_ROOT/target/release/rush" \
        "$REPO_ROOT/target/debug/rush"
    do
        if [ -x "$cand" ]; then
            printf '%s\n' "$cand"
            return 0
        fi
    done
    return 1
}

RUSH_BIN=$(find_rush) || {
    echo "check-claude-snapshot: cannot find rush binary (set RUSH=/path/to/rush or add rush to PATH)" >&2
    exit 2
}

SNAPSHOT=${1:-}
if [ -z "$SNAPSHOT" ]; then
    SNAP_DIR="${HOME:-}/.claude/shell-snapshots"
    if [ ! -d "$SNAP_DIR" ]; then
        echo "check-claude-snapshot: snapshot directory not found: $SNAP_DIR" >&2
        exit 2
    fi
    # Pick most recently modified snapshot-zsh-*.sh
    SNAPSHOT=$(ls -t "$SNAP_DIR"/snapshot-zsh-*.sh 2>/dev/null | head -n 1)
    if [ -z "$SNAPSHOT" ]; then
        echo "check-claude-snapshot: no snapshot-zsh-*.sh found in $SNAP_DIR" >&2
        exit 2
    fi
fi

if [ ! -r "$SNAPSHOT" ]; then
    echo "check-claude-snapshot: cannot read snapshot: $SNAPSHOT" >&2
    exit 2
fi

TMP_SNAP=""
cleanup() {
    if [ -n "$TMP_SNAP" ]; then
        rm -f "$TMP_SNAP"
    fi
}
trap cleanup EXIT INT TERM

TARGET="$SNAPSHOT"
HASH_HOME="${HOME:-}"

# Support template fixtures (e.g. tests/fixtures/claude_grep_function.txt) that use
# @HOME@ / @BASE@ / @PARENT@ / @CLAUDE1@ / @CLAUDE2@ placeholders.
if grep -q '@HOME@' "$SNAPSHOT" && grep -q '@PARENT@' "$SNAPSHOT"; then
    TMP_SNAP=$(mktemp "${TMPDIR:-/tmp}/rush-snap-check.XXXXXX") || exit 2
    sed \
        -e 's|@HOME@|/Users/USER|g' \
        -e 's|@BASE@|/USER|g' \
        -e 's|@PARENT@|/Users|g' \
        -e 's|@CLAUDE1@|/Users/USER/.local/bin/claude|g' \
        -e 's|@CLAUDE2@|/usr/local/bin/claude|g' \
        "$SNAPSHOT" > "$TMP_SNAP"
    TARGET="$TMP_SNAP"
    HASH_HOME="/Users/USER"
fi

RESULT=$(HOME="$HASH_HOME" "$RUSH_BIN" --agent-grep-hash "$TARGET" 2>/dev/null)
STATUS=$?

if [ "$STATUS" -eq 0 ]; then
    case "$RESULT" in
        *"not known"*)
            ;;
        *" known"*)
            printf '%s: %s\n' "$SNAPSHOT" "$RESULT"
            exit 0
            ;;
    esac
fi

if [ -n "$RESULT" ]; then
    printf '%s: %s\n' "$SNAPSHOT" "$RESULT"
else
    printf '%s: not known (missing or unrecognized `function grep`)\n' "$SNAPSHOT"
fi

case "$RESULT" in
    *"diagnostic only"*)
        cat <<'EOF'

Action required after Claude Code update (see README.md -> "Claude Code 改版後"):
  This hash is diagnostic only and CANNOT be added directly to
  `KNOWN_GREP_VERSIONS` in src/agent.rs: either `function grep` appears more
  than once in the snapshot, or its structure did not pass strict verification
  (`grep_function_hash`). Runtime routing safely falls back all `grep` calls
  to zsh.
  1. Ensure the snapshot has a single `function grep { ... }` definition, and
     diff it against the latest fixture in tests/fixtures/.
  2. If the new version changed program checks or `ugrep` flags, update the
     strict verification rules in src/agent.rs (`grep_function_hash`) first.
  3. Re-run scripts/check-claude-snapshot.sh to obtain a strict candidate hash
     before adding a versioned fixture and `KNOWN_GREP_VERSIONS` entry.
EOF
        ;;
    *"strict candidate"*)
        cat <<'EOF'

Action required after Claude Code update (see README.md -> "Claude Code 改版後"):
  The hash above passed strict verification and is a strict candidate not yet
  in `KNOWN_GREP_VERSIONS`. Runtime routing safely falls back all `grep` calls
  to zsh until verified and registered.
  1. Save the new `function grep { ... }` into
     tests/fixtures/claude_grep_function_v<version>.txt (replacing paths with
     @HOME@, @BASE@, @PARENT@, @CLAUDE1@, @CLAUDE2@).
  2. Add a version-specific parity test (e.g., tests/snapshot_<version>.rs,
     modeled on tests/snapshot_2_1_358.rs) that loads
     tests/fixtures/claude_grep_function_v<version>.txt directly and asserts:
     - stdout, stderr, exit status, and fallbacks match /bin/zsh running the
       original function in both C and en_US.UTF-8 locales
     - `RUSH_AGENT_TRACE` routes supported commands to `rush` (so a silent
       fallback to `zsh` cannot pass by accident)
     - a mutated copy of the candidate fixture falls back to `zsh` with
       `function not known`
  3. Register a `KnownGrepVersion` entry (version, strict hash, fixture path,
     opt_guard) in `KNOWN_GREP_VERSIONS` in src/agent.rs, then run your new
     candidate test (and confirm it fails if the candidate fixture is wrong):
     cargo test --locked --test snapshot_<version> -- --nocapture
     Also run the legacy ugrep regression test (uses the fixed legacy 2.1.346
     fixture `tests/fixtures/claude_grep_function.txt`; does NOT test the new
     candidate fixture):
     cargo test --locked --test agent_prefix grep_function_of_claude_code
  4. Commit the candidate fixture, `KNOWN_GREP_VERSIONS` entry, and new test
     only after all checks above pass.
EOF
        ;;
    *)
        cat <<'EOF'

Action required after Claude Code update (see README.md -> "Claude Code 改版後"):
  No `function grep { ... }` block was recognized, so no strict candidate hash
  is available for `KNOWN_GREP_VERSIONS` in src/agent.rs. Runtime routing
  safely falls back all `grep` calls to zsh. Check the snapshot contents and
  re-run scripts/check-claude-snapshot.sh once the function definition is found.
EOF
        ;;
esac

exit 1
