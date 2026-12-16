# 022e Google Workspace CLI

[022 總表](022-google-cli.md) · P0 · 依賴 022b

## 範圍與設計

gws 0.22.5 的 Discovery API 與 helper。

依版本和方法檢查 Discovery 的 GET 路徑與參數。限制 Google 服務來源、保留 OAuth scope 和 Model Armor，無法保證清理設定時回退。

## 進度與限制

現行 npm 入口會啟動 Node 與 gws，Discovery 和登入皆有自己的快取。

## 驗收

- [ ] 第一批 Drive files list/get、Sheets spreadsheets get/values get、Gmail users messages list/get、Calendar events list。
- [ ] 第二批 Docs、Slides、Chat、Tasks、People、Drive permissions 唯讀操作。
- [ ] 第三批 Forms、Meet、Keep、Classroom、Admin Reports、Script、Events、Model Armor。
- [ ] 第四批 schema、--page-all、NDJSON、CSV、YAML、table、+helper、workflow。驗證 24 小時快取、頁數與延遲。
- [ ] 寫入、寄信、分享及檔案傳輸交 022i、022j。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- 相容性證據待補，效能尚未量測。紀錄格式見 [共同驗收](022-google-cli.md#共同驗收)。
- 下一步先驗證呼叫端 GOOGLE_WORKSPACE_CLI_TOKEN、單頁 JSON 與錯誤 JSON。
