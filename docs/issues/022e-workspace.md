# 022e Google Workspace CLI

[022 總表](022-google-cli.md) · P0 · 依賴 022b

## 範圍與設計

gws 0.22.5 的 Discovery API 與 helper。

依版本和方法檢查 Discovery 的 GET 路徑與參數。限制 Google 服務來源、保留 OAuth scope 和 Model Armor，無法保證清理設定時回退。

## 進度與限制

第一批七種 GET 方法支援 `--params`、預設 JSON 與相同的 `--api-version`。只用呼叫端已有的 `GOOGLE_WORKSPACE_CLI_TOKEN`。沿用 24 小時 Discovery 檔，冷啟動向公開 Discovery 取回並在 daemon 記憶體快取。`--page-all` 用每頁一筆 NDJSON 輸出，預設上限 10 頁、延遲 100 ms。原生子集允許 `--page-limit` 1–1000 及 `--page-delay` 0–60000 ms。加密登入、清理設定、helper 和其他格式交回原 CLI。

## 驗收

- [x] 第一批 Drive files list/get、Sheets spreadsheets get/values get、Gmail users messages list/get、Calendar events list。
- [ ] 第二批 Docs、Slides、Chat、Tasks、People、Drive permissions 唯讀操作。
- [ ] 第三批 Forms、Meet、Keep、Classroom、Admin Reports、Script、Events、Model Armor。
- [x] 第四批中的 --page-all、NDJSON、頁數、延遲、重複游標與中途失敗。
- [ ] 第四批 schema、CSV、YAML、table、+helper、workflow。
- [ ] 寫入、寄信、分享及檔案傳輸交 022i、022j。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- `tests/google/reads.rs` 驗證 Discovery、quota、路徑編碼、跨工具 token 和 JSON 錯誤。雙 locale 腳本比對七種原版輸出及分頁形式。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 下一步擴充更多服務與分頁格式。
