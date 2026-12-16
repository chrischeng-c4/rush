# 022b Google API、驗證與 HTTP 共用基礎

[022 總表](022-google-cli.md) · P0 · 依賴 012、017、022a

## 範圍與設計

macOS daemon 上的 Google 與 Kubernetes 唯讀請求。

沿用系統 libcurl、既有 JSON 與 RPC。Linux 只開本機功能。限制端點、重新導向、標頭、總大小與時間，拒絕讓 RPC 成為通用轉送入口。

## 進度與限制

macOS daemon 共用 HTTP/2 連線、分頁游標與錯誤處理。拒絕換行標頭和重新導向。跨信任根的 Kubernetes 請求使用獨立連線。Unix socket 會驗證對端使用者。FIFO 請求與回覆檢查檔案類型、擁有者和權限，不跟隨符號連結。大於 FIFO 原子寫入上限且沒有 socket 的請求走原程式。API 使用嚴格 JSON 解析，拒絕重複鍵、無效的 Unicode 和無法精確重現的數字。UTF-8 按字串區段驗證。

## 驗收

- [x] 保留 017 RPC 與舊 daemon 相容，UDS 和 FIFO 都能回報成功、錯誤或回退。
- [x] 呼叫端 token 不跨請求快取。既有登入依來源、帳戶、設定及目的服務隔離，處理到期、設定切換及 401。
- [x] 驗證 URL 編碼、HTTP 狀態、前綴、分頁、循環 token、逾時、錯誤 JSON 與回應上限，不靜默截斷。
- [x] 測試伺服器僅用假身分。憑證、參數、資源內容不進入錯誤附註、trace、stats 或 debug。
- [x] 分開處理「收到 HTTP 錯誤」和「無法完整解析回應」。只有前者可交給命令的輸出邏輯決定是否保留前頁。游標迴圈、無法解析的 JSON、傳輸與大小限制不會當成完整成功。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- `tests/google/reads.rs` 和 `src/ipc.rs` 的測試驗證 401、403、429、回覆長度、FIFO 與失去回覆。`reflected_access_tokens_are_removed_before_formatting_errors` 驗證 API 回送無已知前綴的 token 時，Cloud、GKE、Storage 與 Workspace 的 message 和 reason 都會遮蔽。`tests/google/reads.rs` 另測 50 萬中文字的 Workspace 分頁與過大整數。`src/curl_ffi.rs` 以本地延遲回應驗證逾時、大小限制與連線恢復。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- [錯誤情境](../../scripts/google_cli_errors.py) 與 [Rust 回歸測試](../../tests/google/errors.rs) 使用本機 HTTPS、合成 OAuth 回應和不存在的帳戶。記憶體內只比對方法、路徑、游標和驗證是否符合預期。格式化前先遮蔽錯誤中嵌套的鍵、值和訊息，包含經 JSON Unicode 逸出的 token。Artifact Registry 的錯誤 JSON 僅從已辨識的欄位重新產生。原始回應與任意 HTTP 標頭不會直接輸出。Projects 遇 429 時另外檢查[診斷所需的公開標頭](022k-verification.md#429-限流)。
- 下一步量測持續並行與連線重用，驗證更多代理設定。
