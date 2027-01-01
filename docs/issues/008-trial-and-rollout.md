# 008 試行與推出

- 狀態：已完成（`src/rollout.rs` `rush agent on/off/status`、`RUSH_AGENT_COMPARE=1`、`scripts/check-claude-snapshot.sh`、`docs/trial-and-rollout.md`、`tests/rollout_008.rs`）
- 優先級：P0
- 依賴：001、002、011。步驟 1 在階段 1 結束後就開始，不需要等 003。

## 問題

目前沒有 agent 實際使用 rush（D3）。**在 011 完成之前，任何 agent 都不得使用 rush**：011 列出的差異（glob 沒有符合時停止整條命令、排序、BOM）會直接改變 agent 的結果。在 rush 內執行的命令，目前只在測試與量測裡驗證過，沒有在真實的 Claude Code session 中長期觀察。要推出，需要三件事：

1. 知道每個 Bash call 走哪條路線（trace）。
2. 比對結果：agent 的命令在 rush 與 zsh 上是否相同。
3. 有一個可以立刻關閉的開關。

回退到 zsh 讓試行可以在 003 完成前開始。試行的 trace 提供各種回退原因的次數，搭配每次可省的 CPU 時間，依[效能與互動設計原則](../performance.md)排定 003a 至 003e 與 019 的順序。

另一個風險：Claude Code 改版後，snapshot 裡的 `function grep` 會變。版本判斷見 [003c](003c-snapshot-functions-and-aliases.md) 的「Claude Code 更新後的 function」。在那之前，`function grep` 的嚴格雜湊不在 `KNOWN_GREP_VERSIONS` 時（或未通過嚴格核對而只產生診斷雜湊時），所有 `grep` 都回到 zsh。這是安全的，但會失去速度，而且不會有任何錯誤訊息。

## 範圍

**分三步推出，每一步由使用者決定**：

1. **一個 session**（階段 1 結束後開始）：設定 `CLAUDE_CODE_SHELL_PREFIX` 只在一個 session，持續觀察，記錄 trace。
2. **數個 session**：需要步驟 1 乾淨（trace 與結果比對沒有未解釋的差異）。擴大到數個 session 由使用者決定。
3. **全部 session**：需要 D3 的決定（見路線圖第 7 節）。

階段 2 的出口條件（試行中至少 **99%** 的 Bash call 不經 zsh；然後 trace 中 zsh 回退為 **0**，持續 **14 天**）是整個階段的出口，不是步驟 1 的出口。99% 是途中的一步，目標是 100%（路線圖第 0 節）。移除 zsh 回退的條件同路線圖規則 9：trace 顯示 14 天沒有使用它，且使用者同意。

**git 與 gh 的試行（階段 4 之後）**：試行先只用唯讀命令（014、013）。寫入命令（015、016）不在試行中重跑，因為重跑會再改變 repo 或公開資料；寫入的比對只在一次性 repo 或本機假伺服器上做。

**每一步都要有的東西**：

- `RUSH_AGENT_TRACE` 的記錄：路線與原因，不含命令文字（或只含原因代碼）。001 的腳本可以用來彙總。
- **結果比對（只限已知唯讀的命令）**：只有已知為唯讀的命令，才會用同一個 invocation 在 zsh 再執行一次，只比對 stdout、stderr、結束狀態；不一致的記錄下來。所有其他命令（會寫入、傳送或刪除的）**從不重跑**，不論它是由 rush 或 zsh 執行。
- 關閉開關：用下面的「一步開啟與關閉」命令。`RUSH_EXTERNAL=1` 只供測試與找錯，不是關閉的方法（見路線圖的設計原則 3）。
- **版本檢查**：`rush --agent-grep-hash <snapshot>` 的 `known`、`function not known: strict candidate` 或 `function not known: diagnostic only; ...`，寫成一個檢查腳本，在 Claude Code 更新後執行。`not known` 時，rush 的 `grep` 會全部回到 zsh；檢查會明確區分可登錄的嚴格候選值與不可直接登錄的診斷值，並指出 README 的「Claude Code 改版後」步驟。

## 一步開啟與關閉（設計原則 5）

目前：開啟要設 `CLAUDE_CODE_SHELL_PREFIX`，並建立名為 `rush-agent` 的連結（或用 `rush --agent-prefix`）。目標：一個命令開啟，一個命令關閉。

提案（rush:console 提出，待使用者確認）：

- 命令名稱：`rush agent on` 與 `rush agent off`。
- 執行前先顯示會改的內容：要改的檔案、舊值、新值。預設只顯示，不寫入；寫入要使用者明確加上確認的旗標。
- 只有使用者執行這個命令時才改設定檔。agent 不執行它，也不修改使用者的設定。
- 關閉會還原開啟前記錄的舊值，而不是把設定刪掉。
- 命令本身不需要 prompt 或 skill 文字告訴 agent。

## 不在範圍

- 新增任何 in-process 的工具（那是 002 至 007）。
- 改變 `~/.zshrc`、`~/.claude/settings.json` 或 cap 設定。這些由使用者自己改。
- Claude Code 更新後的 function 處理（見 [003c](003c-snapshot-functions-and-aliases.md)）。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] 試行腳本與關閉步驟寫在 `docs/`，並可在一分鐘內執行完成。
- [ ] 步驟 1（一個 session）的 trace 摘要包含路線比例與原因計數，與 001 的模式輸出一致。排序時另列各形式的 CPU 量測或註明尚未量測。
- [ ] 結果比對：只對已知唯讀的命令執行第二次；試行期間，這些命令在 rush 與 zsh 的 stdout、stderr、結束狀態不一致的次數為 0；若不為 0，每一筆都有原因與修正記錄。
- [ ] 寫入、傳送或刪除的命令：測試證明它們從不被重跑。
- [ ] 版本檢查腳本在目前的 snapshot 上回報 `known`；用一個假的 snapshot 回報 `not known`，並提示改版步驟。
- [ ] 關閉開關經過實際測試：設與不設 `CLAUDE_CODE_SHELL_PREFIX`，結果與路線都符合預期。
- [ ] 步驟 2 只在步驟 1 乾淨之後開始；步驟 3 只在 D3 決定之後開始。每一步的決定記錄在 issue 內。
- [ ] 011 的所有驗收條件已完成。在此之前沒有任何 agent 設定 `CLAUDE_CODE_SHELL_PREFIX`。
- [ ] 一步開啟與關閉：開啟前顯示變更；確認後寫入；關閉後設定與開啟前相同（在暫存的 HOME 中測試）。
- [ ] 沒有確認旗標時，設定檔不變（測試）。

## 風險

- 比對每個命令會讓 zsh 的成本再次出現，試行期間速度不代表推出後的速度。
- 比對時若命令有副作用（寫檔、刪除、傳送），不能重跑。所以只有已知唯讀的命令才比對（見範圍）。
- trace 若包含命令文字，會有敏感資訊風險。只記錄原因代碼。
