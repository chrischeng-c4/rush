# 022i 串流、大型資料與進階格式

[022 總表](022-google-cli.md) · P0 後續 · 依賴 022c–022g

## 範圍與設計

Cloud、Workspace、Kubernetes 的二進位與分頁串流。

擴充前保留未驗證串流的外部路由。先驗證背壓和取消，支援二進位時保持位元組邊界。

## 進度與限制

Workspace `--page-all` 每頁一次 RPC，呼叫端印完本頁才取下一頁。單頁與其他 RPC 都有 16 MiB 上限，超限會報錯。`gsutil cat` 分段讀取，每段最多 1 MiB，回傳經 Base64 封裝的資料。只在用戶端解碼為二進位。GCS 媒體請求固定同一 generation，完整物件另驗 CRC32C。部分失敗會非零結束，已寫出的前段會保留。`kubectl logs` 非跟隨模式在單次 RPC 內保留日誌換行與前綴。`kubectl wait` 只處理 `--timeout=0` 或 `--timeout=0s` 的單次條件檢查。其他下載及 watch 等留給上游。不可把大型管線測試當成任意串流支援。

## 驗收

- [x] 測試超出 RPC 上限、空結果、NDJSON、部分頁面失敗、SIGPIPE、Ctrl-C 與逾時。
- [x] gsutil cat、Range、二進位及超過單次 RPC 的完整下載。`tests/google/media.rs` 測 17 MiB 加 7 bytes、CRC、Content-Range、generation、斷線及提前關閉。
- [x] `bounded_descriptors_are_reused_across_pages_and_merged_stderr` 讓測試 daemon 只用 64 個描述符，完成 384 次分頁及下載請求。128 KiB stderr 經 `2>&1 | cat` 仍保持內容與 `pipefail` 狀態。
- [ ] 持續串流和長時間檔案描述符回收。
- [x] 比對 Workspace CSV、YAML 和 table 的單頁與多頁結果，Kubernetes JSONPath、JSONPath-as-JSON 和表格輸出子集。
- [x] [JSONPath](022f-kubectl.md#jsonpath-支援範圍) 的負索引、步長、條件、物件與跨頁選取。`selectors_and_slices_see_complete_kubernetes_lists` 驗證兩頁合併，不將無效結果當成成功。
- [x] [HTTP 錯誤與前頁資料](../../tests/google/errors.rs) 依各 CLI 行為保留已取得的列或空輸出。表格要保留欄位定義，Storage 不計算中斷時的總計。這些結果仍在原有 RPC 大小上限內。
- [ ] 其他下載與複合 JSONPath。
- [ ] 驗證 logs -f、watch 等長時間操作不阻塞其他 daemon 工作，不重發已輸出的頁面。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- `tests/google_cli.rs` 驗證 `head` 提早關閉、pipefail、重導向與命令替換。`tests/google/reads.rs` 驗證 SIGINT 會阻止下一頁，單頁 JSON 展開超過上限時不輸出部分結果。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 下一步設計可取消、支援背壓的資料傳輸。
