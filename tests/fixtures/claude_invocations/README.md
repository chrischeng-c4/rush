# Invocations of Claude Code

Each `.inv` file is one string that Claude Code 2.1.346 gave to its shell as the argument of `-c`
(macOS, zsh, 2026-12-12). With `CLAUDE_CODE_SHELL_PREFIX=<prefix>` the same string is the one
argument of the prefix. `tests/agent_prefix.rs` reads these files.

The home directory is `/Users/USER` and the work directory is `/tmp/work` in place of the real paths.
Nothing else is changed.

| File | What it is | How it was recorded |
| --- | --- | --- |
| `bash-quotes.inv` | Bash tool call; the command has single quotes | `ps -ww -o args= -p $$` in the call itself |
| `bash-heredoc.inv` | Bash tool call; some lines and a here-document (no `< /dev/null`) | the same; `ps` prints a newline as `\012`, and the file has the newline |
| `bash-background.inv` | Bash tool call that runs in the background | the same |
| `prefix-echo.inv` | Bash tool call through `CLAUDE_CODE_SHELL_PREFIX`: `echo rec-one` | a prefix program that wrote `$1` to a file (Claude Code of 2026-12-12, `claude -p`) |
| `prefix-quotes.inv` | Bash tool call through the prefix; the command has single quotes and a pipeline | the same |
| `prefix-heredoc.inv` | Bash tool call through the prefix; a here-document, three lines | the same |
| `prefix-cd.inv` | Bash tool call through the prefix; `cd /tmp && pwd` | the same |
| `hook-status.inv` | hook command: a path | a prefix program that wrote `$1` to a file |
| `hook-args.inv` | hook command: a path and arguments | the same |
| `hook-compound.inv` | hook command: an `if` statement of `/bin/sh` | the same |
| `mcp-server.inv` | start of an MCP server | the same |

The `bash-*.inv` files were not recorded through the prefix: `claude -p` could not log in at that
time. The `prefix-*.inv` files were recorded later on the same day, through the prefix. They show
that the first part of the preamble is not the same with a prefix:

    without a prefix:  \\builtin setopt NO_EXTENDED_GLOB ... 2>/dev/null || true
    with a prefix:     { \\builtin shopt -u extglob failglob || \\builtin setopt NO_EXTENDED_GLOB ...; } >/dev/null 2>&1 || true

rush knows both forms. The hook commands and the MCP server were recorded through the prefix.
