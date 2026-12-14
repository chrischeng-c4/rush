# 003c snapshot 的 function 與 alias

- 狀態：已完成（`KNOWN_GREP_VERSIONS` 雙版本 fixture + 無害 `diff` alias；未知版本回退 `function not known`）
- 優先級：P0
- 依賴：001、011

## 問題

Claude Code 在 snapshot 裡寫入 function 與 alias。命令名稱若是 snapshot 裡的 function 或 alias，rush 目前交給 zsh（見 README 的「snapshot 裡定義的 alias 與 function 一律走 zsh」）。

占全部 call 的 1.4%（83 筆，2026-12-13）：

| 名稱 | 原因 |
|---|---|
| `find` | Claude Code 的 function（內建 bfs）；6,000 筆樣本中 65 筆 |
| `diff` | alias；6,000 筆樣本中 8 筆（alias 含非無害旗標） |
| `g`、`pkill`、`rg` 等 | 次數未量測（合計在 1.4% 內） |

`grep` 的 function 不在本議題：見 [002](002-grep-many-files.md)。

另一件事：使用者的 `.zshrc` 裡的 function 與 alias 也要能用。目前 rush 只在 snapshot 的 alias 與 function 有「無害 alias」例外（README）；要替換 zsh，rush 必須自己執行 snapshot 的 alias 與 function，而不是交給 zsh。

## 範圍

1. **`find`**：確認 snapshot 的 function 與 `find` 的 bfs 行為相同之後，才接手；先從既有形式開始（`-name`、`-type`、`-maxdepth`）。其餘形式交給 zsh（回退）。
2. **`diff`**：alias 是無害旗標時才接手（與 README 的「只加上無害旗標的 alias」相同規則）。
3. **`g`、`pkill`、`rg` 等**：先量出每個名稱的形式與次數，再逐一決定。
4. **執行 snapshot 的 alias 與 function**：這是本議題最大的工作。rush 要能解析並執行 snapshot 裡的 zsh function 內容（zsh 語法，見 003a），或先證明某個 function 可以由 rush 內建版本取代。在證明之前，維持交給 zsh。
5. **版本判斷**：snapshot 的 function 由 Claude Code 產生，可能改版。版本判斷見下面的「Claude Code 更新後的 function」。

## Claude Code 更新後的 function（設計原則 6）

目前：`GREP_FUNCTION_HASH`（`src/agent.rs`）寫死在程式裡；Claude Code 改版後，要人工改雜湊與 fixture（見 README 的步驟）。

目標：更新後的 function 不需要人工改程式；在證明之前，回退保留。

提案（rush:console 提出，待使用者確認）：

1. rush 保存每個已知 Claude Code 版本的 function（`tests/fixtures/` 中，一版一份）。
2. 找到的 function 與某一已知版本相同：使用該版本的規則。
3. 不同：回退到 zsh，trace 寫 `function not known`。不以「看起來像」接手。
4. 只有經由 **rush 的新版本發行**才接受新版：發行時附上新版的 fixture 與測試，證明新版與某一已知版的差異，不影響 rush 接手的任何形式（例如只差路徑或版本字串）。
5. **執行時從不猜測**：rush 在執行時不自動接受未知的 function。
6. 發行之前，未知版本的命令回到 zsh，trace 有記錄。

## 不在範圍

- `grep` 的 function（見 002）。
- `ls`、`cat` 等由 rush 內建執行、但不是 snapshot function 的名稱（已在 004 與既有的 TOOLS 中）。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] 每個名稱有一行結論：接手、維持 zsh（回退），或不做，並附理由。
- [ ] 每個接手的 function 或 alias 的版本判斷依「Claude Code 更新後的 function」處理：不認得的版本交給 zsh，trace 寫 `function not known`；更新時不需要手改程式（測試用兩份 fixture 驗證）。
- [ ] 每個接手的形式，C 與 en_US.UTF-8 各與 zsh 比對 stdout、stderr、結束狀態，全部相同。
- [ ] `.zshrc` 的 function 與 alias 的測試：在 snapshot 有定義時，rush 的結果與 zsh 相同（使用測試用的 `.zshrc` 片段，不使用使用者真實的設定檔）。
- [ ] 用 001 的模式重算：本議題的原因次數降到 0，或每個回退寫明理由。

## 風險

- Claude Code 改版會讓雜湊不符，所有相關命令回到 zsh。這是安全的，但會失去速度，而且沒有錯誤訊息（見上面的「更新後的 function」與 008 的版本檢查）。
- 執行 snapshot 的 function 需要理解 zsh 語法與語意。這比單純的 `find` 接手大得多；範圍要先小。
- `find` 的 bfs 順序與 `find` 的 depth-first 順序可能不同（比對時要先確認）。

## 各名稱結論（2026-12-14）

| 名稱 | 結論 | 理由 |
|---|---|---|
| `grep`（Claude Code function） | 版本化雜湊表接手 | 以 `KNOWN_GREP_VERSIONS` 對應 `tests/fixtures/claude_grep_function_v*.txt`；未知版本不猜測，回退 zsh 並記錄 `function not known` |
| `diff`（無害 alias） | 接手 | 僅當 alias 只加 `--color=auto` / `--color` 且輸出非終端機（`CLICOLOR_FORCE` 未設定）時接手；`diff -u`、`--color=always`、`colordiff` 等維持回退 |
| `ls` / `grep`（無害 alias） | 接手 | 沿用既有 `soft_alias` 規則 |
| `find`、`g`、`pkill`、`rg` 及 `.zshrc` 自訂 function / 非無害 alias | 維持回退 | 未知 function 記錄 `function not known` 交給 zsh，執行時從不猜測 |
