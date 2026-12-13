# 003 減少其他原因的 zsh 回退

- 狀態：未開始
- 優先級：P0
- 依賴：001（先知道每個原因占多少）、011（agent 模式先與 zsh 結果相同）

## 問題

除了 `grep`（見 002），6,000 筆樣本（2026-12-13，rush:console）中還有這些原因讓命令回到 zsh：

| 原因 | 次數 | 目前的 README 說明 |
|---|---:|---|
| 命令名稱不是字面值（例如 `$cmd args`） | 184 | 無法在路由時決定 |
| `find`（snapshot 的 function） | 65 | 一律交給 zsh |
| `which`（zsh builtin） | 22 | `which` 在 agent path 上交給 zsh |
| 不支援的 `${...}` 形式 | 22 | 解析失敗 |
| process substitution `<(...)`、`>(...)` | 17 | 不支援 |
| `source` | 9 | rush 有 `source` builtin，回退的原因未確認 |
| `diff`（alias） | 8 | alias 含非無害旗標 |
| pipeline 最後一段會改變 shell | 7 | 路由規則 |
| `time` | 6 | 不支援 `time` 關鍵字（parser 沒有處理） |

回退的代價：`which git` 在 agent path 上，zsh + snapshot 是 13.55 ms，rush prefix 是 15.93 ms（2026-12-12，BENCHMARKS.md）。路由後又回退，比直接用 zsh 慢。所以每個能在路由時判斷的原因都值得處理。

## 範圍

逐項處理，每項先確認原因，再決定能否接手：

1. **命令名稱是變數**：只在變數的值可以由 script 本身確定（例如字面值指定）時接手。否則維持 zsh。
2. **`find`、`diff` 作為 snapshot 的 function 或 alias**：確認 function 的內容與 `find` 的 bfs 相同之後，才接手；先從 `find` 的既有形式（`-name`、`-type`、`-maxdepth`）開始。`diff` 只在 alias 是無害旗標時。
3. **`which`**：確認 zsh 的 `which` 會回報 alias 與 function 的情況，rush 只在沒有 alias 與 function 的名稱上接手。
4. **`${...}` 形式**：先列出 22 筆的形式，只實作被證明的那幾種。
5. **process substitution**：先確認是否能在 rush 內以暫存 fifo 實作；若不能，維持 zsh。
6. **`source`**：確認回退的原因（rush 有 `source` builtin，但這 9 筆可能是 snapshot 或路徑相關）。
7. **pipeline 最後一段改變 shell**：確認這類命令（例如 `cd`、`export`）是否能在 rush 內保持相同結果。
8. **`time`**：`time` 是 zsh 的關鍵字，輸出格式與 bash 不同；若要接手，先與 zsh 比對輸出格式。

## 不在範圍

- `grep` 的多檔案與遞迴（見 002）。
- 命令名稱本身不在 rush 內的工具（見 004 至 007）。

## 驗收條件

- [ ] 每個原因都有一行結論：接手、維持 zsh，或不做，並附理由。
- [ ] 每個接手的形式都有 C 與 en_US.UTF-8 的比對測試，stdout、stderr、結束狀態與 zsh 相同。
- [ ] 用 001 的模式重新計算，表中被接手的原因次數降到 0，或已寫明不接手的理由。
- [ ] 每個新增的形式在 `RUSH_TOOL_STRICT=1` 下不印出 `not an in-process form`。
- [ ] `tests/agent_guard.rs` 與 `tests/agent_prefix.rs` 全部通過。

## 風險

- `find` 與 `diff` 的 snapshot function 由 Claude Code 產生，可能改版。要有雜湊檢查（見 008）。
- 路由的判斷若錯，命令會在 rush 內以不同方式執行。每項接手都要有一個反例測試（應該交給 zsh 的形式）。
- `time` 與 `which` 的輸出格式和 zsh 不同，比對時要注意 locale 與 `TZ`。
