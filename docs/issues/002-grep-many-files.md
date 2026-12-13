# 002 `grep` 多個檔案與資料夾

- 狀態：進行中（分支 `claude/grep-many-files-990d5a`，由另一個 session 處理）
- 優先級：P0
- 依賴：D1（多檔與遞迴 `grep` 的輸出順序，見[路線圖第 7 節](../roadmap.md#7-待使用者決定)）。建議選項 A。

## 分支現況（未審查）

- 分支 `claude/grep-many-files-990d5a` 有 `c372e5b`（BOM 的修正）與 `834b8b9`（錯誤訊息的文字），**尚未審查**。BOM 的問題見 [011](011-agent-mode-differs-from-zsh.md)。
- 選項 B 的實作（多檔搜尋交給 zsh）：只要兩個以上的檔案匹配，仍交給 zsh，所以多數多檔搜尋沒有改善。在 3000 個檔案、第二個匹配很晚出現的搜尋中，CPU 為 154 ms，對照為 116 ms（rush:console 提供的數字；兩者對照的條件以該分支的報告為準）。
- 選項 A 不需要回到 zsh 決定順序。
- 分支的 README 寫有它已接手的精確形式清單（尚未審查）。以那份清單為準，本文件不重複列出。

## 問題

Claude Code 的 `grep` 是 snapshot 裡的 function（ugrep）。現在 rush 只在兩種形式接手（見 [README](../../README.md) 的「Claude Code 的 `function grep`」）：搜尋**單一個一般文字檔**，與**讀 stdin**。其他形式，包括多個檔案與 `-r`，全部交給 zsh。

`grep` 出現在 45% 的 Bash call（2026-12-13，rush:console）。這是最大的單一原因：6,000 筆樣本中 2126 筆是 `grep` 的 function。

多檔案的輸出順序有問題（D1）：用 zsh 執行 `grep -rn`、`grep -rln`、`grep -n` 對多個檔案，30 次執行出現 30 種不同的檔案順序（2026-12-13）。所以 rush 不能只是「照系統的 grep 做」，而要先決定順序。

## 範圍

- 多個檔案與 `-r`、`-R` 加目錄的 `grep`，在 rush 內執行。
- 順序依 D1 的決定。建議（選項 A）：固定順序，例如依路徑排序（使用與 `sort` 相同的 locale 規則）。
- 與單一檔案的規則一致：同樣的旗標限制、同樣的 UTF-8 與大小上限、同樣的 binary 與 CRLF 不接手規則。
- 結束狀態：有任何檔案匹配為 0，全部不符為 1，錯誤為 2。

## 不在範圍

- `-f` 與長選項等其他形式，維持交給 zsh 或系統程式。
- 注意：`-w`、`-x`、`-m`、`-L`、`--include`、`--exclude` 不在本 issue 的排除清單中。分支已對部分形式接手，哪些形式的精確清單以分支 README 為準（尚未審查）。
- `GREP_OPTIONS` 有值時的行為。維持交給 zsh。
- symlink 與特殊檔。維持交給 zsh。

## 驗收條件

- [ ] D1 已決定，並寫進 README 或 `docs/`。
- [ ] `tests/tools.rs` 與 `tests/agent_prefix.rs` 新增的多檔案案例，對 C 與 en_US.UTF-8 各與 zsh 經 snapshot 的 Claude Code `function grep`（ugrep）比對，而不是系統 grep。stdout 在依檔案排序後相同（zsh 本身在多檔搜尋沒有穩定順序）；每個檔案內的行順序、stderr、結束狀態必須完全相同。
- [ ] `RUSH_TOOL_STRICT=1 rush -c 'grep -rn foo dir'` 不印出 `not an in-process form`。
- [ ] 量測：`grep -rn` 的 CPU 時間，對 zsh + snapshot 的差距以 `examples/agentbench.rs` 的格式重量，結果寫入 BENCHMARKS.md。
- [ ] 未接手的形式照舊交給 zsh；`tests/agent_prefix.rs` 中既有的 `GREP_SHARED_CASES`、`GREP_PIPEFAIL_CASES`、`GREP_OWN_INPUT_CASES` 全部通過。

## 風險

- 多檔案的內容比對與單一檔案不同：要處理檔名前綴（`-H`、`-h` 的預設值）與 `-c`、`-l` 的計數。
- 比對對象是 ugrep，不是系統 grep；系統 grep 的結果不能作為依據。ugrep 與系統 grep 的細節不同（例如 `-r` 是否跟隨 symlink），所以接手範圍要小，寧可多交給 zsh。
- 多檔搜尋的順序在 zsh 本身不穩定（D1 的量測），因此比對時要先依檔案排序，只有檔案之間的順序可以不同。
- 若 Claude Code 改版，`GREP_FUNCTION_HASH` 會失效，所有 grep 都回到 zsh（見 008）。
