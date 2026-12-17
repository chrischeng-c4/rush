# 010 原生工具的安全

- 狀態：未開始
- 優先級：P1
- 依賴：008

## 問題

`Cargo.toml` 的 `[profile.release]` 設定了 `panic = "abort"`（已確認）。所以 in-process 的工具只要 panic，整個 rush process 結束，包括同一個 script 的其他命令。外部程式出錯只影響那一個程式，而 in-process 工具出錯會影響整個 shell。

隨著 002 至 009 增加更多 in-process 的工具，這個風險會增加。

另外還有：

- 記憶體：in-process 工具讀整個輸入。現有上限不一致：`tail` 每個檔案 8 MiB；`grep` 在 agent 路徑讀 stdin 為 16 MB，在內建工具路徑檔案總大小為 64 MiB（見 README）。超過上限時的行為要一致。
- Ctrl-C 與逾時：in-process 工具在 shell process 內執行，`timeout` 與 Ctrl-C 的行為與外部程式不同。
- 錯誤回報：工具的錯誤訊息格式要與系統程式相同（例如 `grep: 檔案: No such file or directory`）。

## 範圍

1. **量測 panic 的影響**：找出 in-process 工具中可能 panic 的位置（索引、`unwrap`、`expect`、切片）。逐一改為回傳錯誤碼，或在執行前檢查。
2. **決定 panic 的處理**：評估 `panic = "unwind"` 加 `catch_unwind` 的成本（大小與速度）；若成本可接受，改用它，並在工具呼叫外包一層。若不接受，維持 `abort`，但要求所有 in-process 工具不得 panic（以測試保證）。
3. **記憶體上限**：定義每個工具的上限，超過時交給外部程式（已有的做法：`grep` 16 MB、`tail` 8 MiB），並寫成統一的規則。
4. **Ctrl-C 與逾時**：確認 in-process 工具在收到 SIGINT 時的行為：與外部程式相同（結束，狀態 130）。
5. **錯誤回報**：列出各工具的錯誤訊息，與系統程式比對。

## 不在範圍

- 改變 `panic = "abort"` 以外的 release 設定，除非 2 的決定需要。
- 新工具的功能（那是 004 至 007）。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] 所有 in-process 工具的 panic 位置列表，每一處有結論（已修正、已證明不可能、或已改成回傳錯誤）。
- [ ] 一個測試：對每個 in-process 工具，餵入會觸發錯誤的輸入（非 UTF-8、超長行、缺少檔案、權限不足），shell 不結束，結束狀態與系統程式相同。
- [ ] 記憶體上限的規則寫在 README，並有測試：超過上限的輸入交給外部程式，輸出相同。
- [ ] Ctrl-C 測試（pty 上）：in-process 工具在執行中收到 SIGINT，shell 的結束狀態與外部程式相同。
- [ ] 量測：`panic = "unwind"` 的二進位大小與 CPU 時間差，寫入 BENCHMARKS.md（若決定改用）。

## 風險

- `catch_unwind` 會增加大小與速度成本。BENCHMARKS.md 已記錄 rush 的大小與 CPU 優勢，要先量。
- 把 panic 改成錯誤碼會改變錯誤訊息，要與系統程式比對。
- 這個 issue 排在 004 之前，因為 004 之後的工具會在 shell process 內執行更多工作。見[路線圖第 5 節](../roadmap.md#5-階段與順序)。
