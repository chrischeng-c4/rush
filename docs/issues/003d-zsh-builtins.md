# 003d zsh 的內建命令

- 狀態：已完成（`builtins::zsh_which`、`typeset`、`setopt`；`source`/`.`/`time` 維持 zsh 回退）
- 優先級：P0
- 依賴：001、011

## 問題

以下命令是 zsh 的 builtin 或關鍵字。rush 沒有在 agent 路徑上接手它們，所以交給 zsh（占全部 call 的 0.7%，41 筆，2026-12-13）：

| 命令 | 次數（2026-12-13） | 現況 |
|---|---:|---|
| `which` | 22 | `which` 在 `src/tools.rs` 的 TOOLS 裡，但 agent 路徑上交給 zsh（zsh 的 `which` 會回報 alias 與 function） |
| `source` | 9 | rush 有 `source` builtin；回退的原因未確認 |
| `time` | 6 | zsh 的關鍵字，rush 的 parser 沒有處理；輸出格式與 bash 不同 |
| `setopt`、`typeset`、`.` | 4 筆（41 − 22 − 9 − 6，由合計推算，未逐一量測） | 未量測 |

## 範圍

1. **`which`**：確認 zsh 的 `which` 會回報 alias 與 function 的情況。rush 只在名稱沒有 alias 與 function 時接手；否則交給 zsh。
2. **`source`**：先確認回退的原因（這 9 筆可能與 snapshot 或路徑相關）。確認之後，決定接手或維持回退。
3. **`time`**：`time` 是 zsh 的關鍵字，輸出格式與 bash 不同。若要接手，先與 zsh 比對輸出格式，包含 locale 與 `TZ`。
4. **`setopt`、`typeset`、`.`**：先量出次數，再逐一決定。

## 不在範圍

- zsh 的整組選項（例如 `setopt` 影響 glob 的行為）。那些與 003a 與 011 的差分測試有關，不在本議題內決定。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] 每個命令有一行結論：接手、維持 zsh（回退），或不做，並附理由。
- [ ] `which` 的接手：有 alias 或 function 時交給 zsh，結果相同；沒有時與 zsh 的 `which` 輸出相同（C 與 en_US.UTF-8）。
- [ ] `time` 的接手（若有）：輸出格式與 zsh 相同，含 locale 與 `TZ`。
- [ ] 每個接手的形式，stdout、stderr、結束狀態與 zsh 相同。
- [ ] 用 001 的模式重算：本議題的原因次數降到 0，或每個回退寫明理由。

## 風險

- `which` 的結果依 alias、function、PATH 而定。路由時要確認這三者都可以在 rush 內判斷。
- `time` 的輸出含有時間與 locale，比對時要固定環境。

## 各命令結論（2026-12-14）

| 命令 | 結論 | 理由 |
|---|---|---|
| `which` | 接手（無 alias/function 時） | 實作 zsh `which` 輸出格式（含 `-a`、`--`、reserved word、builtin、`PATH`、`<name> not found`）；目標為 snapshot alias/function 或 script function，或含其他旗標/非字面名稱時回退 zsh |
| `local` | 接手（既有限定形式） | 函式內 `local name=val` 與首次 `local name` 接手；其餘旗標或重複宣告回退 zsh |
| `typeset` | 接手（純 `name=val` 形式） | 無旗標且皆為安全變數指派時在函式內等同 `local`、頂層等同指派；含 `-i`/`-a`/`-A` 等旗標或無引數列印回退 zsh |
| `setopt` | 接手（已知選項） | `pipefail`/`errexit`/`nounset`/`noglob`/`xtrace`（含 `NO_` 否定與大小寫底線正規化）接手；其餘選項回退 zsh |
| `source` / `.` | 維持回退 | 載入檔案內容在路由時未知（可能含任意 zsh 語法、alias 或需 guard 檢查的命令），維持交給 zsh |
| `time` | 維持回退 | zsh 關鍵字輸出受 `TIMEFMT`、locale 與管線 rusage 影響，維持交給 zsh |
