# 022e Google Workspace CLI

[022 總表](022-google-cli.md) · P0 · 依賴 022b

## 範圍與設計

gws 0.22.5 的 Discovery API 與 helper。

依版本和方法檢查 Discovery 的 GET 路徑與參數。限制 Google 服務來源、保留 OAuth scope 和 Model Armor，無法保證清理設定時回退。

## 進度與限制

所有服務與別名的指令樹由 Discovery 文件產生；所有 Discovery 讀取與寫入方法（`GET`/`POST`/`PUT`/`PATCH`/`DELETE`，含 `--json`、`--upload`、`--upload-content-type`、`--dry-run`、`--sanitize`）、help、參數錯誤、`--params`、四種 `--format`、`--page-all`、`--output` 串流下載、`gws schema`、`gws generate-skills` 與 `sheets +read` 由 Rush 原生處理（[024 階段 c、d](024-gws-native.md#階段-d-的實作41)，與原版的差異也列在那裡）。access token 可用呼叫端的 `GOOGLE_WORKSPACE_CLI_TOKEN`；macOS 上沒有設定時，Rush 依原版順序讀取憑證並自行更新 token（[024 階段 a](024-gws-native.md)）。`gws auth` 的各子指令也由 Rush 處理。其他 helper 和 workflow（階段 e）與例外環境（proxy、自訂 CA、`.env`、`GOOGLE_WORKSPACE_CLI_LOG*`）在 `PATH` 有原版時交回原 CLI；`PATH` 沒有原版時於 stderr 指出不支援的部分與需要原版 `gws` 並以 exit 3 結束（不回報 `command not found` / 127）。

寫入送出後絕不自動重送，也不再交回原版 `gws` 重做。Rush 在自己處理的指令上遇到解不開的憑證時保留該檔案並報錯（exit 2）。

原版 0.22.5 啟動時會載入從目前目錄往上找到的第一個 `.env`。Rush 不解析它：若內容出現 `GOOGLE_`、`GWS_`、proxy 或 CA／TLS 變數名稱（不分大小寫），或檔案無法讀取、不是一般檔案、超過 1 MiB，整個 `gws` 指令交回原 CLI。

## 驗收

- [x] 第一批 Drive files list/get、Sheets spreadsheets get/values get、Gmail users messages list/get、Calendar events list。
- [x] 第二批 Docs、Slides、Chat、Tasks、People、Drive permissions 唯讀操作。
- [x] 第三批 Forms、Meet、Keep、Classroom、Admin Reports、Script 和 Events 的部分 GET。
- [ ] 原版 0.22.5 的 Model Armor 只提供 helper。實測兩個模板 GET 原始命令均為 exit 3，維持外部。
- [x] 第四批中的 --page-all、NDJSON、頁數、延遲、重複游標與中途失敗。
- [x] 第四批方法 schema、CSV、YAML、table 及多頁標題。表格與 CSV 每頁最多 256 欄、100 萬格。
- [x] `schema` 方法、型別及受限的 `--resolve-refs`。`gws sheets +read --spreadsheet ID --range A1:B5` 共用 values.get。0.22.5 的 +read 會忽略 `--format csv` 或 `table` 並輸出 JSON，已比對。
- [x] API 失敗時在 stdout 輸出包含 code、message、reason 的 JSON，stderr 另有 `error[api]` 診斷。已測 `--page-all` 的後頁失敗會保留前頁，退出碼為 1。錯誤欄位與訊息先遮蔽呼叫端 token。
- [x] 會影響 gws 的 `.env`（目前目錄或上層）交回原 CLI；無關的 `.env` 維持 native。測試在 `tests/google/dotenv.rs`。
- [ ] 其他 helper 與 workflow。
- [ ] 寫入、寄信、分享及檔案傳輸交 022i、022j。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- [方法及參數明細](../../tests/fixtures/google/workspace/methods.json) 記錄可用命令、版本、實際主機、Discovery 修訂版、第一個 OAuth scope 與假參數。[來源說明](../../tests/fixtures/google/workspace/SOURCE.md) 說明重現步驟。呼叫端既有 token 沿用其原始授權，Rush 不自動要求額外 scope。
- `tests/google_workspace_cli.rs` 重放 gws 0.22.5 錄下的 help、錯誤、請求、輸出、`schema` 與 skills。
- `tests/google/reads.rs` 驗證 Discovery、quota、路徑編碼、跨工具 token 和 JSON 錯誤。`tests/google_cli.rs` 覆蓋無登入的 schema、快取過期及來源變更。雙 locale 實測 57 種 GET、分頁、格式、schema 與 +read 共 114 組相符。另以完整公開 Discovery 快取比對 39 個方法、39 個型別及 5 個參照展開案例，兩種 locale 共 166 組全部相符。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 0.22.5 的 `gmail +read`、`gmail +triage`、`calendar +agenda` 與 `workflow +meeting-prep` 實測繞過 Discovery 快取內的測試端點。測試代理已在本機拒絕對外連線，沒有用實際帳戶驗證，保留外部執行。`+triage` 與 `+agenda` 即使提供 `--dry-run` 仍嘗試發出讀取，不能當作離線路徑。
- 下一步驗證既有登入及常用 helper 的參數與輸出。
