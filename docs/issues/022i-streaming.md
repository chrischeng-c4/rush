# 022i 串流、大型資料與進階格式

[022 總表](022-google-cli.md) · P0 後續 · 依賴 022c–022g

## 範圍與設計

Cloud、Workspace、Kubernetes 的二進位與分頁串流。

擴充前保留未驗證串流的外部路由。先驗證背壓和取消，支援二進位時保持位元組邊界。

## 進度與限制

既有 RPC 是單行 UTF-8 JSON，讀取端約 16 MiB 上限。

## 驗收

- [ ] 驗證大於 RPC 上限、二進位、空輸入、部分頁面失敗、SIGPIPE、Ctrl-C、逾時及檔案描述符回收。
- [ ] 比對 NDJSON、CSV、YAML、table、JSONPath、gsutil cat、Range、下載。
- [ ] 驗證 logs -f、watch 等長時間操作不阻塞其他 daemon 工作，不重發已輸出的頁面。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- 相容性證據待補，效能尚未量測。紀錄格式見 [共同驗收](022-google-cli.md#共同驗收)。
- 下一步先量測大回應及下游提早停止的行為。
