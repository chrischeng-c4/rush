# 001 依形式量測覆蓋率

- 已實作[形式分類](../../src/form.rs)、`--agent-coverage` 和 [`rush stats`](../daemon.md)。[測試](../../tests/form_coverage.rs)涵蓋分類與路由。[路線圖](../roadmap.md)保留原始 6,000 筆統計，repo 內尚未找到第 2 項的離線彙整腳本與對照報告。
- 優先級：P0
- 依賴：無

[021](021-agent-pipelines.md) 把 `find -print0` 和 `xargs -0` 列為可辨識的匿名形式。Claude 的 find 函式直接使用原生 helper 時，`route=rush` 配合 `status=external` 是預期結果。靜態分類不會執行工具或讀取管線資料，無法預知輸入大小、內容錯誤、實際分批或子命令是否需要外部執行。驗證時另讀 trace 和實測 CPU。

[023](023-partial-pipeline-fusion.md) 保留 `fusible` 表示是否至少有一條頂層管線能整條合併，另以 `fusible_edges` 計算各頂層管線中相鄰段落可能共用程序的連接總數。例如 `cat f | grep x | /bin/cat | sort | uniq` 會得到 `false` 和 `2`。這是靜態候選值，不會展開 glob 或讀取輸入檔。實際 PATH、函式、TTY、選項和內容都會影響執行結果。

## 原始問題（2026-12-13）

目前 M2（屬於 shell 語法或小工具的命令，在 rush 內執行的比例）只按命令名稱計算，是 **94.6%**（2026-12-13，rush:console）。這個數字沒有看參數。例如 `grep -r`、`sed -i`、`find -exec` 與 `sort -k` 的名稱都對，但形式不在 rush 內，實際的比例一定更低。在沒有真實數字之前，無法排定 003 到 010 的優先順序。

同時，目前沒有辦法在不執行命令的情況下知道某個 Bash call 會走哪條路線。

## 範圍

1. 一個量測模式（例如 `rush --agent-coverage`，或 `RUSH_AGENT_TRACE` 之外的獨立模式）：輸入一個 invocation，輸出它的路由（`rush`、`zsh`、`sh`、`blocked`）與原因，對每個命令判斷「是否會在 rush 內執行」。**不執行任何命令**。
2. 一支腳本，讀 Claude Code 的 transcript，對每筆 Bash call 呼叫上面的模式，只輸出總數：各路線的次數、各原因的次數、各命令名稱的次數、按形式的覆蓋率。
3. 輸出的格式是總數表，例如 `route=rush 3100`、`reason=grep-function 2126`。
4. **擴大到 `git`、`gh`、`glab`、`gcloud`**。對每個工具列出匿名形式（例如 `gh api -X` 與 `gh api` 的 GET）與次數，評估哪些子集值得內建。
5. 先區分 shell 回退和直接執行原工具。另列內建、daemon、拒絕及未分類的次數。M2 供優化時參考，內建率不作為支援門檻。

## 不在範圍

- 改變任何路由規則。這個 issue 只量，不改。
- 把命令文字存到檔案或印出來。指令可能含有密碼、token 或路徑。腳本只保留計數。
- 讀取 transcript 以外的資料。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] 模式對一個已知的 invocation（`tests/fixtures/claude_invocations/` 裡的）輸出的路由，與 `RUSH_AGENT_TRACE` 實際記錄的相同。
- [ ] 模式執行時不產生任何子程序（可用 `dtruss` 之外的方式驗證，例如測試中檢查沒有呼叫 `posix_spawn`；或以 `RUSH_TOOL_STRICT=1` 與空的 `PATH` 驗證）。
- [ ] 腳本對 6,000 筆樣本的輸出，與 rush:console 的 2026-12-13 數字（`route=rush` 約 58.3%）在計算定義相同時一致；若定義不同，兩者的差異要寫在報告裡。
- [ ] 腳本的輸出與 transcript 中的指令文字無關：把輸出 grep 不到任何命令的字元（例如用一個含密碼字樣的假 transcript 測試）。
- [ ] 報告包含「按形式的 M2」一個數字，並列出前 20 個未覆蓋的形式（只列形式的種類，例如 `grep -r`，不列完整指令）。

## 風險

- 命令名稱可能來自變數或 `$(...)`，只能歸到「無法判斷」。這一類要單獨計數。
- 形式的分類規則若太細，會讓表格很長；若太粗，會高估覆蓋率。報告要寫出分類規則。
- 腳本讀的 transcript 可能含個人資料。腳本只輸出計數，不輸出原始列。
