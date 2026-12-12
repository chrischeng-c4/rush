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
| `hook-status.inv` | hook command: a path | a prefix program that wrote `$1` to a file |
| `hook-args.inv` | hook command: a path and arguments | the same |
| `hook-compound.inv` | hook command: an `if` statement of `/bin/sh` | the same |
| `mcp-server.inv` | start of an MCP server | the same |

The Bash tool calls were not recorded through the prefix: `claude -p` could not log in on the day of
the recording. The hook commands and the MCP server were.
