# 003 替換 zsh：其他原因的回退（總表）

- 狀態：已完成（003a 至 003e 全部完成；`tests/zsh_fallbacks_parity.rs`）
- 優先級：P0
- 依賴：001（先知道每個原因占多少）、011（agent 模式先與 zsh 結果相同）

## 目標

使用者決定（2026-12-13）：rush 要 100% 替換 agent 的 zsh。本 issue 是「其他原因」的總表；`grep` 的 function 由 [002](002-grep-many-files.md) 處理。

每個子 issue 要小到一個 session 可以完成。原始順序由 `rush:console` 排定。後續回退優化用實際次數和每次可省的 CPU 時間估算[整機效益](../performance.md)，並保留無法證明相容的回退。

## 問題

6,000 筆樣本（2026-12-13，rush:console）中，2487 筆（**41.5%**）經 zsh。依原因分組：

| 組別 | 占全部 call | 次數 | 處理議題 |
|---|---:|---:|---|
| Claude Code 的 `grep` function | 35.4% | 2126 | 002 |
| 命令名稱不是字面值（變數） | 3.1% | 184 | 003b |
| `find`、`diff`、`g`、`pkill`、`rg` 等，作為 function 或 alias | 1.4% | 83 | 003c |
| shell 語法：`${...}`、`<(...)`、陣列、`[[ ]]`、brace、`**`、MULTIOS | 0.8% | 46 | 003a |
| zsh 的命令：`which`、`source`、`time`、`setopt`、`typeset`、`.` | 0.7% | 41 | 003d |
| 最後一段會改變 shell | 0.1% | 約 7 | 003e |

前兩組由 002 與 003b 接手之後，剩下約 2.95%（177 筆）仍經 zsh，也就是約 97% 的 call 不經 zsh。要到 100%，003a 至 003e 都要做。

回退的代價：`which git` 在 agent path 上，zsh + snapshot 是 13.55 ms，rush prefix 是 15.93 ms（2026-12-12，BENCHMARKS.md）。路由後又回退，比直接用 zsh 慢。所以每個能在路由時判斷的原因都值得處理。

## 子議題

| 議題 | 內容 | 占比 |
|---|---|---:|
| [003a](003a-zsh-syntax.md) | zsh 語法：`${...}`、process substitution、陣列、`[[ ]]`、brace、`**`、MULTIOS | 0.8% |
| [003b](003b-command-name-from-variable.md) | 命令名稱是變數 | 3.1% |
| [003c](003c-snapshot-functions-and-aliases.md) | snapshot 的 function 與 alias：`find`、`diff`、`g`、`pkill`、`rg`；rush 執行 snapshot 的 alias 與 function，`.zshrc` 的 function 也要能用 | 1.4% |
| [003d](003d-zsh-builtins.md) | zsh 的內建命令：`which`、`source`、`time`、`setopt`、`typeset`、`.` | 0.7% |
| [003e](003e-last-pipeline-command.md) | 最後一段改變 shell | 0.1% |

## 範圍（總表）

- 每個子議題先確認原因，再決定能否接手：接手、維持 zsh（回退），或不做，並附理由。
- 每個接手的形式都有 C 與 en_US.UTF-8 的比對測試，stdout、stderr、結束狀態與 zsh 相同。
- 每個接手的形式都有一個反例測試：應該交給 zsh 的形式，確實交給 zsh。

## 不在範圍

- `grep` 的多檔案與遞迴（見 002）。
- 命令名稱本身不在 rush 內的工具（見 004 至 007）。

## 驗收條件（總表）

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] 每個子議題（003a 至 003e）都有一行結論：接手、維持 zsh（回退），或不做，並附理由。
- [ ] 用 001 的模式重新計算 6,000 筆樣本：上表中被接手的原因次數降到 0，或已寫明不接手的理由（每個回退都有理由）。
- [ ] 每個新增的形式在 `RUSH_TOOL_STRICT=1` 下不印出 `not an in-process form`。
- [ ] `tests/agent_guard.rs` 與 `tests/agent_prefix.rs` 全部通過。

## 風險

- 路由的判斷若錯，命令會在 rush 內以不同方式執行。每項接手都要有反例測試。
- 不同子議題的風險不同，見各子議題。
