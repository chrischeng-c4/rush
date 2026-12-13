# 008 試行與推出

- 狀態：未開始
- 優先級：P0
- 依賴：001、002、003、011

## 問題

目前沒有 agent 實際使用 rush（D3）。**在 011 完成之前，任何 agent 都不得使用 rush**：011 列出的差異（glob 沒有符合時停止整條命令、排序、BOM）會直接改變 agent 的結果。在 rush 內執行的命令，目前只在測試與量測裡驗證過，沒有在真實的 Claude Code session 中長期觀察。要推出，需要三件事：

1. 知道每個 Bash call 走哪條路線（trace）。
2. 比對結果：agent 的命令在 rush 與 zsh 上是否相同。
3. 有一個可以立刻關閉的開關。

另一個風險：Claude Code 改版後，snapshot 裡的 `function grep` 會變。rush 的 `GREP_FUNCTION_HASH` 會不符，所有 `grep` 都回到 zsh。這是安全的，但會失去速度，而且不會有任何錯誤訊息。需要有一個檢查，讓它在改版後被發現。

## 範圍

**分三步推出，每一步由使用者決定**：

1. **一個 session**：設定 `CLAUDE_CODE_SHELL_PREFIX` 只在一個 session，持續觀察。出口：試行中至少 **99%** 的 Bash call 不經 zsh；然後 trace 中 zsh 回退為 **0**，持續 **14 天**（路線圖階段 2 的出口）。
   - 99% 是途中的一步，目標是 100%（路線圖第 0 節）。
   - 移除 zsh 回退的條件同路線圖規則 9：trace 顯示 14 天沒有使用它，且使用者同意。
2. **數個 session**：trace 與結果比對都正常之後，擴大到數個 session。
3. **全部 session**：D3 的決定。

**git 與 gh 的試行（階段 4 之後）**：試行先只用唯讀命令（014、013）。寫入命令（015、016）不在試行中重跑，因為重跑會再改變 repo 或公開資料；寫入的比對只在一次性 repo 或本機假伺服器上做。

**每一步都要有的東西**：

- `RUSH_AGENT_TRACE` 的記錄：路線與原因，不含命令文字（或只含原因代碼）。001 的腳本可以用來彙總。
- 結果比對：對每個 rush 執行的命令，用同一個 invocation 在 zsh 執行一次（只在試行期間，且只比對 stdout、stderr、結束狀態），不一致的記錄下來。
- 關閉開關：不設 `CLAUDE_CODE_SHELL_PREFIX` 即可回到原來的路徑；`RUSH_EXTERNAL=1` 關閉內建工具。
- **版本檢查**：`rush --agent-grep-hash <snapshot>` 的 `known` 或 `not known`，寫成一個檢查腳本，在 Claude Code 更新後執行。`not known` 時，rush 的 `grep` 會全部回到 zsh；檢查要明確告訴使用者，並指出 README 的「Claude Code 改版後」步驟。

## 不在範圍

- 新增任何 in-process 的工具（那是 002 至 007）。
- 改變 `~/.zshrc`、`~/.claude/settings.json` 或 cap 設定。這些由使用者自己改。

## 驗收條件

- [ ] 試行腳本與關閉步驟寫在 `docs/`，並可在一分鐘內執行完成。
- [ ] 第一步（一個 session）的 trace 摘要：路線比例與原因計數，與 001 的模式輸出一致。
- [ ] 結果比對：試行期間，rush 與 zsh 的 stdout、stderr、結束狀態不一致的次數為 0；若不為 0，每一筆都有原因與修正記錄。
- [ ] 版本檢查腳本在目前的 snapshot 上回報 `known`；用一個假的 snapshot 回報 `not known`，並提示改版步驟。
- [ ] 關閉開關經過實際測試：設與不設 `CLAUDE_CODE_SHELL_PREFIX`，結果與路線都符合預期。
- [ ] 推出的每一步都有使用者的明確決定，記錄在 issue 內。
- [ ] 011 的所有驗收條件已完成。在此之前沒有任何 agent 設定 `CLAUDE_CODE_SHELL_PREFIX`。

## 風險

- 比對每個命令會讓 zsh 的成本再次出現，試行期間速度不代表推出後的速度。
- 比對時若命令有副作用（寫檔、刪除），不能在試行中重跑。比對只能用在唯讀命令，或在暫存目錄中執行。
- trace 若包含命令文字，會有敏感資訊風險。只記錄原因代碼。
