# 022e Google Workspace CLI

[022 總表](022-google-cli.md) · P0 · 依賴 022b

## 範圍與設計

gws 0.22.5 的 Discovery API 與 helper。

依版本和方法檢查 Discovery 的 GET 路徑與參數。限制 Google 服務來源、保留 OAuth scope 和 Model Armor，無法保證清理設定時回退。

## 進度與限制

目前 16 個服務、39 個 GET 方法支援 `--params`、預設 JSON 與相同的 `--api-version`。access token 可用呼叫端的 `GOOGLE_WORKSPACE_CLI_TOKEN`；macOS 上沒有設定時，Rush 依原版順序讀取憑證並自行更新 token（[024 階段 a](024-gws-native.md)）。`gws auth status`、`export`、`logout` 由 Rush 原生處理。沿用 24 小時 Discovery 檔，冷啟動向公開 Discovery 取回並在 daemon 記憶體快取。`--page-all` 用每頁一筆 NDJSON 輸出，預設上限 10 頁、延遲 100 ms。原生子集允許 `--page-limit` 1–1000 及 `--page-delay` 0–60000 ms。`--format` 可用 json、csv、yaml、table。`gws schema <服務.資源.方法>` 和 `gws schema <服務.型別>` 只接受未過期且符合服務、版本、來源和方法的 Discovery 檔，不需要 token。`--resolve-refs` 支援本機無循環參照，展開深度限 48 層、額外複製預算 4 MiB。`auth login`、`auth setup` 也由 Rush 原生處理（[024 階段 b](024-gws-native.md)）。清理設定、其他 helper 和 workflow 交回原 CLI。

寫入類指令目前仍交給原版 `gws`；原版遇到解不開的憑證時可能把它刪掉。Rush 只在自己處理的指令上保留該檔案。

原版 0.22.5 啟動時會載入從目前目錄往上找到的第一個 `.env`。Rush 不解析它：若內容出現 `GOOGLE_`、`GWS_`、proxy 或 CA／TLS 變數名稱（不分大小寫），或檔案無法讀取、不是一般檔案、超過 1 MiB，native 讀取與 `schema` 交回原 CLI。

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
- `tests/google/reads.rs` 驗證 Discovery、quota、路徑編碼、跨工具 token 和 JSON 錯誤。`tests/google_cli.rs` 覆蓋無登入的 schema、快取過期及來源變更。雙 locale 實測 57 種 GET、分頁、格式、schema 與 +read 共 114 組相符。另以完整公開 Discovery 快取比對 39 個方法、39 個型別及 5 個參照展開案例，兩種 locale 共 166 組全部相符。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 0.22.5 的 `gmail +read`、`gmail +triage`、`calendar +agenda` 與 `workflow +meeting-prep` 實測繞過 Discovery 快取內的測試端點。測試代理已在本機拒絕對外連線，沒有用實際帳戶驗證，保留外部執行。`+triage` 與 `+agenda` 即使提供 `--dry-run` 仍嘗試發出讀取，不能當作離線路徑。
- 下一步驗證既有登入及常用 helper 的參數與輸出。
