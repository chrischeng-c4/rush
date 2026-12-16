# 022b Google API、驗證與 HTTP 共用基礎

[022 總表](022-google-cli.md) · P0 · 依賴 012、017、022a

## 範圍與設計

macOS daemon 上的 Google 與 Kubernetes 唯讀請求。

沿用系統 libcurl、既有 JSON 與 RPC。Linux 只開本機功能。限制端點、重新導向、標頭、總大小與時間，拒絕讓 RPC 成為通用轉送入口。

## 進度與限制

已有 gcloud_read、curl 連線池、token cache、UDS 和 FIFO。跨工具共用傳輸須隔離身分。

## 驗收

- [ ] 保留 017 RPC 與舊 daemon 相容，UDS 和 FIFO 都能回報成功、錯誤或回退。
- [ ] 呼叫端 token 不跨請求快取。既有登入依來源、帳戶、設定及目的服務隔離，處理到期、設定切換及 401。
- [ ] 驗證 URL 編碼、HTTP 狀態、前綴、分頁、循環 token、逾時、錯誤 JSON 與回應上限，不靜默截斷。
- [ ] 測試伺服器僅用假身分。憑證、參數、資源內容不進入錯誤附註、trace、stats 或 debug。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- 相容性證據待補，效能尚未量測。紀錄格式見 [共同驗收](022-google-cli.md#共同驗收)。
- 下一步先定義共用 GET、分頁和錯誤介面，再接各工具。
