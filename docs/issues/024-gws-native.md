# 024 gws 原生支援（含登入）

**版本 1.0 · 2026-12-17 · P0**　GitHub [#37](https://github.com/chrischeng-c4/rush/issues/37) · [022 總表](022-google-cli.md) · [索引](README.md)

## 決定

2026-12-17 使用者決定：Rush 完整原生支援 [gws 0.22.5](https://github.com/googleworkspace/cli/tree/v0.22.5)，沒有安裝原版的機器也能使用。範圍含 OAuth 設定與登入、相同的憑證與設定檔、全部 Discovery API 方法（讀寫）、helpers 與 workflows。stdout、stderr、結束狀態和副作用比照原版。

這是「不為內建率重寫整套 CLI」的例外，只適用 `gws`。其他 CLI 仍依 [022](022-google-cli.md)。

本文件是設計與計畫。階段 a（[#38](https://github.com/chrischeng-c4/rush/issues/38)，[PR #72](https://github.com/chrischeng-c4/rush/pull/72)）、階段 b（[#39](https://github.com/chrischeng-c4/rush/issues/39)，[PR #79](https://github.com/chrischeng-c4/rush/pull/79)）與階段 c（[#40](https://github.com/chrischeng-c4/rush/issues/40)）已完成；階段 d（[#41](https://github.com/chrischeng-c4/rush/issues/41)）的設計與切分見下方；階段 e 之後尚未實作。指令的支援範圍以 [022e](022e-workspace.md) 為準。

原版 `gws` 遇到解不開的憑證時可能把它刪掉；Rush 在自己處理的指令上保留該檔案並報錯（exit 2）。隨著階段 d 接手所有 Discovery 寫入方法，只有尚未實作的 helper／workflow（階段 e，[#42](https://github.com/chrischeng-c4/rush/issues/42)）與例外環境（proxy、自訂 CA、`.env`、`GOOGLE_WORKSPACE_CLI_LOG*`）仍交給原版。

## 階段

| 階段 | GitHub | 內容 | 依賴 |
|---|---|---|---|
| a | [#38](https://github.com/chrischeng-c4/rush/issues/38) | 憑證、設定、token 更新、`auth status/logout/export` | — |
| b | [#39](https://github.com/chrischeng-c4/rush/issues/39) | `auth setup/login` | a |
| c | [#40](https://github.com/chrischeng-c4/rush/issues/40) | 全部讀取方法、指令樹、help、Discovery、格式、`schema`、`generate-skills` | a |
| d | [#41](https://github.com/chrischeng-c4/rush/issues/41) | 寫入、上傳下載、`--dry-run`、Model Armor | c |
| e | [#42](https://github.com/chrischeng-c4/rush/issues/42) | helpers 與 workflows | d |
| f | [#43](https://github.com/chrischeng-c4/rush/issues/43) | 移除對原版的依賴、回退規則 | a–e |

順序是 a → b、c → d → e → f。b 與 c 可以並行。f 全部完成前，不宣稱可以不裝原版。

## 原版行為摘要

以下來自 0.22.5 原始碼，實作時以差分測試確認。

### 指令

- `gws <服務>[:版本] <資源…> <方法>`。指令樹由 Discovery 文件產生。
- 服務：`drive`、`sheets`、`gmail`、`calendar`、`admin-reports`/`reports`、`docs`、`slides`、`tasks`、`people`、`chat`、`classroom`、`forms`、`keep`、`meet`、`events`、`modelarmor`、`script`、`workflow`/`wf`。
- 其他入口：`auth login|setup|status|export|logout`、`schema`、`generate-skills`、`--help`、`--version`。
- 全域旗標：`--format json|table|yaml|csv`、`--dry-run`、`--sanitize`、`--api-version`。
- 方法旗標：`--params`、`--json`、`--upload`、`--upload-content-type`、`-o/--output`、`--page-all`、`--page-limit`、`--page-delay`。

### helpers 與 workflows

| 服務 | 命令 |
|---|---|
| gmail | `+send`、`+reply`、`+reply-all`、`+forward`、`+read`、`+triage`、`+watch` |
| sheets | `+append`、`+read` |
| docs | `+write` |
| chat | `+send` |
| drive | `+upload` |
| script | `+push` |
| calendar | `+insert`、`+agenda` |
| events | `+subscribe`、`+renew` |
| modelarmor | `+sanitize-prompt`、`+sanitize-response`、`+create-template` |
| workflow | `+standup-report`、`+meeting-prep`、`+email-to-task`、`+weekly-digest`、`+file-announce` |

多數 helper 直接呼叫固定主機，不使用 Discovery 的 `rootUrl`。

### 結束狀態

| code | 意義 |
|---:|---|
| 0 | 成功 |
| 1 | API 錯誤 |
| 2 | 驗證或憑證錯誤 |
| 3 | 參數錯誤 |
| 4 | Discovery 失敗 |
| 5 | 其他 |

錯誤在 stdout 輸出 JSON，在 stderr 輸出 `error[類別]:`。

### 登入與 OAuth client

gws 沒有內建 OAuth client。使用者自己在 Google Cloud Console 建立 Desktop client，存成 `client_secret.json`，或用 `GOOGLE_WORKSPACE_CLI_CLIENT_ID` 與 `GOOGLE_WORKSPACE_CLI_CLIENT_SECRET`。`auth setup` 需要 `gcloud` 來選專案和啟用 API。Rush 沿用這個做法，不發放 client。

## 架構

```
rush（形式判斷、路由、guard）
 └─ src/google/workspace/
     ├─ config       設定目錄、環境變數
     ├─ credentials  憑證來源、加密、keyring、token 更新
     ├─ auth         setup、login、status、export、logout
     ├─ discovery    取得、快取、指令樹、help
     ├─ execute      請求組裝、分頁、上傳下載、輸出
     └─ helpers      helpers 與 workflows
```

- **方法來源。** 通用執行器讀 Discovery 文件，取代目前編譯期的 39 筆方法表。文件只決定路徑與參數。主機另行限制為 HTTPS 的 `*.googleapis.com`，加上固定的 OAuth 端點。帶 `Authorization` 的請求不跟隨重新導向。
- **執行位置。** 一般讀寫沿用 [daemon](../daemon.md) 的連線池。寫入使用獨立的 RPC 類型，不重試。登入、上傳下載與長時間命令在用戶端行程執行，需要時才 `dlopen` 系統 `libcurl`。這是對[路線圖 D4](../roadmap.md#7-待使用者決定)「只在 daemon 載入」的局部調整。其他命令的啟動成本不得增加。
- **自訂代理與 CA。** 現在遇到這些設定會交回原版。沒有原版時，用戶端行程必須自己支援。
- **授權。** 原版是 Apache-2.0。移植邏輯或文字時保留出處與授權聲明。

## 憑證格式

| 檔案（預設在 `~/.config/gws`） | 內容 |
|---|---|
| `client_secret.json` | OAuth client（`installed` 物件） |
| `credentials.enc` | 12 byte nonce，接 AES-256-GCM 密文與 tag。明文是 `authorized_user` JSON |
| `credentials.json` | 明文憑證。只讀取，Rush 不建立 |
| `token_cache.json`、`sa_token_cache.json` | 同樣加密的 token 快取 |
| `.encryption_key` | base64 金鑰。`file` 後端使用 |
| `cache/<api>_<版本>.json` | Discovery 快取，24 小時 |

金鑰預設放在 keyring（service `gws-cli`，account 為 `$USER`）。`GOOGLE_WORKSPACE_CLI_KEYRING_BACKEND=file` 改用檔案。在 macOS 上，原版取得 keyring 金鑰後會刪除 `.encryption_key`。

憑證來源依序為：`GOOGLE_WORKSPACE_CLI_TOKEN`、`GOOGLE_WORKSPACE_CLI_CREDENTIALS_FILE`、`credentials.enc`、`credentials.json`、`GOOGLE_APPLICATION_CREDENTIALS`、gcloud ADC。

token 快取的 JSON 序列化格式（尤其到期時間）由原版依賴的函式庫決定。要用原版產生的樣本確認，不能只看欄位名稱推定。

token 快取已用原版 0.22.5 的樣本確認（`tests/fixtures/google/gws-auth/`）：外層是 `scope 排序後以空白連接 → token` 的物件，欄位為 `access_token`、`refresh_token`、`expires_at`、`id_token`；`expires_at` 是 `[年, 年內第幾天, 時, 分, 秒, 奈秒, 時差時, 時差分, 時差秒]`。

## 階段 a 的實作（#38）

支援 `gws auth status`、`gws auth export [--unmasked]`、`gws auth logout`，以及既有原生讀取在沒有 `GOOGLE_WORKSPACE_CLI_TOKEN` 時自行取得 access token。只在 macOS。

- **加密與簽章** 用 `ring`（AES-256-GCM，以及服務帳戶 JWT 的 RS256），一個相依即可涵蓋兩者。keychain 以 `dlopen` 載入 Security.framework，其他命令不受影響。
- **token 請求的重新導向。** 與原版一樣會跟隨（`curl_ffi` 目前沒有不跟隨的 POST）。端點限於 Google 主機；之後應改為不跟隨。
- **keychain 提示。** 只有 stdin 與 stderr 都是終端時才允許系統跳出授權視窗。否則讀取失敗，交回原版。
- **token 更新** 在用戶端行程，經系統 `libcurl`。端點只允許 Google 的固定主機；服務帳戶的 `token_uri` 只允許 `accounts.google.com` 與 `*.googleapis.com` 的 HTTPS。

與原版刻意不同之處（依「已決定 3：不破壞使用者的登入」）：

| 情況 | 原版 | Rush |
|---|---|---|
| `credentials.enc` 解不開 | 刪除它與 token 快取，改試下一個來源 | 保留，停止並報錯（exit 2，原生讀取也不交回原版） |
| 解密時沒有任何金鑰 | 產生新金鑰 | 不產生 |
| 寫 token 快取時沒有任何金鑰 | 產生新金鑰 | `file` 後端產生 `.encryption_key`；keyring 後端不快取。Rush 建立的 keychain 項目可能讓原版讀不到（階段 b 登入時再處理） |
| 寫 token 快取用哪把金鑰 | keyring 的 | 解開憑證的那把 |
| keychain 有金鑰 | 立即刪除 `.encryption_key` | 用該金鑰解密成功，且檔案內是同一把金鑰才刪除 |
| keychain 沒有金鑰、檔案有 | 產生新金鑰 | 使用檔案金鑰 |
| token 快取解不開 | 警告，之後覆寫 | 警告，不覆寫 |

下列情況不由原生處理，交回原版（沒有原版時回報非原生形式，階段 f 再定案）：階段 a、b 以外的 `auth` 形式（含 help 與參數錯誤）、代理或自訂 CA（僅需要連網時）、可能生效的 `.env`、`GOOGLE_WORKSPACE_CLI_LOG*`、解析不了的 `client_secret.json`（原版訊息含 Rust 函式庫的行列位置）。

## 階段 b 的實作（#39）

支援 `gws auth login [--readonly|--full|--scopes <清單>] [-s|--services <清單>]` 與 `gws auth setup [--project <id>] [--login] [--dry-run]`。只在 macOS。

- **執行位置。** 在用戶端行程，輸出邊執行邊寫出（授權網址要在等待回呼前印出）。放在管線或 `$(…)` 時另開子行程。
- **回呼。** 只綁 `127.0.0.1` 與 `::1`（同一個埠號），`redirect_uri` 是 `http://localhost:<埠號>`。只接受 `GET /?…` 且 `state` 相符的請求；其他請求回 400 並繼續等。
- **寫出的檔案。** 與原版相同：`client_secret.json`（不存在時）、`credentials.enc`。Rush 不建立 `credentials.tmp`，換到 token 之前不寫任何憑證。
- **金鑰。** `keyring` 後端沿用既有 keychain 項目；沒有項目時用有效的 `.encryption_key`，再沒有才產生，並建立 keychain 項目（service `gws-cli`）。寫完憑證後刪除 `.encryption_key`（同原版）。keychain 讀不到時（例如項目由原版建立而呼叫端不能回應授權視窗），在印出網址前就停止；有原版則交回原版。
- **keychain 項目由兩個程式共用。** 項目只信任建立它的程式。Rush 建立的項目，原版第一次讀取時 macOS 會詢問一次；無法回應視窗的呼叫會失敗。反向亦同。重新建置 Rush 後也可能再次詢問。
- **`setup` 的 `gcloud` 呼叫** 順序與參數同原版；啟用 API 最多同時 5 個。

與原版刻意不同之處：

| 情況 | 原版 | Rush |
|---|---|---|
| 授權網址 | 沒有 `state`、PKCE | 加上 `state`、`code_challenge`、`code_challenge_method=S256` |
| 等待回呼 | 沒有逾時 | 5 分鐘後停止（exit 2） |
| 回呼帶 `error=` 且 `state` 相符 | 繼續等 | 停止並報出該錯誤（exit 2） |
| token 端點回錯誤 | 函式庫的錯誤文字 | `Token exchange failed with status <狀態>: <內容>` |
| 登入成功 | 保留舊的 token 快取 | 刪除兩個 token 快取，避免沿用前一個帳戶的 access token |
| 逐行提示的 scope 清單按 `q` | 用預設 scope 繼續（全螢幕選單按 Esc） | 取消登入（exit 3） |
| keychain 項目內容不是有效金鑰 | 覆寫 | 保留並報錯 |
| 互動畫面（stdin 是終端機） | 全螢幕選單 | `PATH` 有原版時交回原版；沒有時用逐行提示。scope 只列固定清單 |

交回原版的情況與階段 a 相同：help 與參數錯誤、代理或自訂 CA、可能生效的 `.env`、`GOOGLE_WORKSPACE_CLI_LOG*`。

## 階段 c 的實作（#40）

指令樹、help、參數錯誤、Discovery、所有 `GET` 方法、`schema`、`generate-skills` 由 Rush 處理。取代原本編譯期的方法表。

- **指令樹。** 從 Discovery 文件產生，加上固定的 helper 定義（help 需要）。解析與 help 排版照 gws 使用的 `clap` 4.6 行為自行實作，不加相依。
- **Discovery。** 快取 `cache/<api>_<版本>.json`，24 小時。過期或沒有時，先取 `https://www.googleapis.com/discovery/v1/apis/<api>/<版本>/rest`，失敗再取 `https://<api>.googleapis.com/$discovery/rest?version=<版本>`，寫回同一個檔案。抓取在用戶端行程，不帶任何憑證。
- **主機。** 組好的最終網址必須是 `https://` 加上 `*.googleapis.com`，沒有使用者資訊與埠號；否則在取得 token 前停止（exit 4）。daemon 收到請求後再檢查一次。帶 `Authorization` 的請求不跟隨重新導向。
- **執行位置。** 解析與輸出格式在用戶端行程；一般讀取經 daemon 發送（沿用連線池），daemon 不可用或回應不是文字時改由用戶端行程直接讀取。讀取可安全重試。
- **不必讀文件就能交回。** `PATH` 上有原版時，下列指令在讀取或抓取 Discovery 之前就交回原版（help 除外）：內建索引（`writes.rs`，由 `scripts/gws-writes-index.py` 從公開 Discovery 產生）列為非 `GET` 的方法、`sheets +read` 以外的 helper、帶 `--json`、`--upload`、`--sanitize` 或清理設定的指令。它們的參數錯誤也由原版回報。索引沒有的方法照一般路徑判斷。
- **寫檔。** Discovery 快取與 skills 先寫名稱不可預測、以 `O_EXCL` 建立的暫存檔再改名；快取檔 0600，Rush 建立的目錄 0700。
- **仍交回原版。** 非 `GET` 方法的執行（含其 `--dry-run`）、`--json`、`--upload`、`--sanitize` 與對應環境變數、`sheets +read` 以外的 helper 與 workflow（階段 d、e）；help 與參數錯誤除外。另有代理或自訂 CA（需要連網時）、可能生效的 `.env`、`GOOGLE_WORKSPACE_CLI_LOG*`。
- **測試。** `tests/google_workspace_cli.rs` 重放由 gws 0.22.5 錄下的輸出（`tests/fixtures/google/gws-cli/`，用 `scripts/gws-cli-golden.py` 重錄），對象是本機假服務與裁剪過的公開 Discovery 文件。

### 與原版不同、待使用者決定

下列是做不到逐字相符，或刻意不同的項目。

| 情況 | 原版 | Rush |
|---|---|---|
| 訊息中列出 Discovery 名稱（`schema` 找不到型別、資源或方法） | 順序每次不同 | 依字母排序 |
| 缺少多個必要的查詢參數 | 回報哪一個不固定 | 路徑參數依 `parameterOrder`，其餘回報字母序第一個 |
| 回應 3xx | 跟隨（同主機帶著 token） | 不跟隨，回報 API 錯誤 |
| 網路或 Discovery 連線失敗 | 訊息含 Rust HTTP 函式庫的錯誤鏈 | exit code 相同，訊息是 Rush 的文字 |
| Discovery 指向非 Google 主機 | 照送 | 停止（exit 4） |
| stdout 是終端機（資料、`schema`、help） | 原樣輸出控制字元與雙向控制符號 | 移除 |
| `--output`／預設下載檔 | 整個檔案串流，沒有大小與時間上限 | 先讀進記憶體，上限 256 MiB、30 秒（`curl_ffi` 目前的限制）；超過交回原版 |
| 下載檔權限 | 新檔依 `umask`，既有檔案不變 | 一律 0600；目的地不是一般檔案時拒絕 |
| 下載目的地是符號連結 | 寫到連結目標 | 拒絕（exit 3） |
| `generate-skills` 的 skill 目錄、`SKILL.md` 或索引是符號連結，或名稱含路徑分隔 | 照寫，可能落在目前目錄外 | 拒絕（exit 3） |
| `--page-all` 第二頁以後大到無法轉成表格或 CSV | 照轉 | 保留前幾頁，回報錯誤（exit 5） |

## 階段 d 的實作（#41）

所有 Discovery 寫入方法（`POST`、`PUT`、`PATCH`、`DELETE`，含寄信與分享類方法）、`--json`、`--dry-run`、multipart 串流上傳（`--upload`、`--upload-content-type`）、串流下載（`--output`／`alt=media`）與 Model Armor 全域回應清理（`--sanitize` 與環境變數）由 Rush 原生處理。helpers 與 workflows 留給階段 e（[#42](https://github.com/chrischeng-c4/rush/issues/42)）。

### 切分計畫

階段 d 切為兩個各自可獨立審查的 PR，依賴前置錯誤訊息 PR（#387，Refs #43）：

1. **d-1（核心寫入與單次送出保證）**：`--json` 解析與 Discovery schema 驗證、`POST`/`PUT`/`PATCH`/`DELETE`（含寄信 `gmail.users.messages.send`／`drafts`、分享 `drive.permissions.*` 等）、`--dry-run`、獨立 daemon RPC `gws_write`（不重試）、送出後不再回退原版、guard 可見性與 `RUSH_AGENT_COMPARE` 不重跑寫入測試。
2. **d-2（串流上傳下載與 Model Armor）**：用戶端行程串流 multipart 上傳（`--upload`、`--upload-content-type`，O(64 KiB) 記憶體支援大於 16 MiB 檔案）、用戶端行程串流下載（解除 256 MiB 記憶體上限）、Model Armor 全域 `--sanitize`（`warn`／`block` 模式）。

### 設計重點

- **請求驗證與 `--dry-run`。** `--json` 解析為 JSON 後，依 Discovery 文件 `method.request.$ref` 對 `schemas` 驗證必填欄位、未知欄位、型別、陣列元素、巢狀物件、`$ref` 與 `enum`（對照 gws 0.22.5 `executor.rs`）；驗證失敗回 exit 3 且不送出任何 HTTP 請求。`--dry-run` 在本地完成 `--params`、`--json`、`--upload` 路徑與 URL 組裝後，輸出含 `body`、`dry_run`、`is_multipart_upload`、`method`、`query_params`、`url` 的結果（支援四種 `--format`），不送出 API 寫入。
- **獨立寫入 RPC（`gws_write`）與單次送出保證。**
  - 一般寫入（無 `--upload`、無 `--output` 且請求體不超過 `RPC_LIMIT / 2`）透過獨立 RPC `op: "gws_write"` 經 daemon 連線池發送；daemon 未啟動或 body 過大時改於用戶端行程單次送出。
  - `curl_ffi` 對非 `GET`/`HEAD` 請求一律設定 `CURLOPT_FRESH_CONNECT = 1`（避免 libcurl 在過期 keep-alive 連線上自動重送）與 `CURLOPT_FOLLOWLOCATION = 0`（絕不跟隨重新導向）。
  - **絕不自動重送**：遇到 `429`、`5xx`、逾時、斷線、daemon 回覆遺失或任何錯誤皆不自動重送；一旦開始送出，即使發生傳輸錯誤、逾時或回應過大無法轉表／CSV，也絕不回傳 `fallback` 或交回原版 `gws` 重做。結果不明（逾時、斷線、daemon 回覆遺失）時回報 exit 5 並於 stderr 附上 `WRITE_MAY_HAVE_HAPPENED` 提示。
- **主機與憑證安全。** 沿用階段 c 的主機白名單：最終請求網址（含上傳的 `mediaUpload.protocols.simple.path` 與 Model Armor 的 `https://modelarmor.{location}.rep.googleapis.com/v1/...`）必須通過 `discovery::allowed`（限 `https://*.googleapis.com`，無使用者資訊與自訂埠號），否則在取得 token 前即停止（exit 4）。daemon 收到 `gws_write` 時再次驗證主機與 HTTP 動詞。token 與敏感欄位在錯誤訊息、daemon stats 與 debug log 一律遮蔽。
- **上傳與下載在用戶端行程串流執行。**
  - `--upload` 與 `--output` 皆以 `inside_cwd` 驗證路徑不得逸出目前目錄（含拒絕控制字元、危險 Unicode 與指向目錄外的符號連結）。
  - multipart 上傳使用 `multipart/related; boundary=gws_boundary_<16 hex>`，依序串流 JSON metadata 與檔案內容並預先計算精確 `Content-Length`，經 libcurl `CURLOPT_READFUNCTION` 分塊讀取（O(64 KiB) 記憶體，可處理大於 16 MiB 的檔案）。MIME 優先序比照 gws 0.22.5：`--upload-content-type` > 檔名副檔名推斷 > metadata 的 `mimeType` > `application/octet-stream`（清掉控制字元防標頭注入）。
  - 媒體下載改為邊收邊寫入目標檔（`O_NOFOLLOW`、`0600`、僅限一般檔案），不再受 256 MiB 記憶體緩衝上限限制。
- **Model Armor（`--sanitize`）。** 支援 `--sanitize <TEMPLATE>` 與環境變數 `GOOGLE_WORKSPACE_CLI_SANITIZE_TEMPLATE`、`GOOGLE_WORKSPACE_CLI_SANITIZE_MODE`（`warn` 預設／`block`）。從 template 擷取 `location`（僅允許安全主機字元）並以 `https://www.googleapis.com/auth/cloud-platform` scope 的 token 呼叫 `POST https://modelarmor.{location}.rep.googleapis.com/v1/{template}:sanitizeUserPrompt`。`MATCH_FOUND` 且 `warn` 時於 stderr 印出警告並於 JSON 回應加入 `_sanitization`；`MATCH_FOUND` 且 `block` 時輸出 `{"error": "Content blocked by Model Armor", "sanitizationResult": ...}` 並以 exit 5 結束。依 2026-12-31 使用者決定，Model Armor API 失敗或缺少 token 時比照原版 0.22.5（fail-open：於 stderr 印出清理過的警告並保留原始回應）。
- **guard 與 `RUSH_AGENT_COMPARE`。** 所有 `gws` 寫入路徑（直接執行、`--agent-prefix`、`zsh`/`bash`/`sh` shim、管線、命令替換）都經過 `guard::check` 與 `guard::deny_argv`（不繞過 guard）。依 2026-12-31 使用者決定，本階段先不在 `src/guard.rs` 新增 `gws` 專屬阻擋規則（避免與未合併 PR #375 衝突，若需要刪除阻擋規則另開後續 PR）。`RUSH_AGENT_COMPARE=1` 依 `rollout::is_strictly_readonly_program` 不包含 `gws`，絕不重跑寫入。
- **與原版刻意不同或已知限制（階段 d）**：
  - 測試環境未安裝原版 `gws`，階段 d 依 Apache-2.0 授權的 `googleworkspace/cli` v0.22.5 原始碼實作並以本機假服務驗證；錄製 golden 樣本待有原版環境時補齊。
  - 上傳副檔名 MIME 推斷使用內建常見副檔名對照表（不新增第三方 crate），未列出的副檔名退回 metadata `mimeType` 或 `application/octet-stream`。
  - Model Armor `location` 額外限制必須構成合法 `https://*.googleapis.com` 主機名稱，防止非預期字元導向其他主機。
  - 寫入若因傳輸中斷或逾時導致結果不明，於 stderr 附加 Rush 的不確定狀態提示，且不自動重送。

## 威脅模型（概要）

| 保護對象 | 要求 |
|---|---|
| refresh token、client secret、私鑰 | 只在需要時解密。不寫入 log、trace、stats 或錯誤訊息。RPC 只傳短效 access token |
| access token | 只送往允許的主機。不跨帳戶、設定或工具快取 |
| 不受信任的 Discovery、API 回應 | 不能指定主機或任意本機路徑。輸出到終端前清理控制字元 |
| loopback 回呼 | 只綁本機位址，驗證 `state`，使用 PKCE，有逾時 |
| 寫入 | guard 看得到。結果不明不重放 |
| 本機檔案 | 上傳、附件、輸出沿用原版的路徑限制。新檔 0600、目錄 0700、原子寫入 |

不在範圍內：已能以同一使用者身分執行任意程式的攻擊者。

## 測試

測試和輔助程式一律用 common::command 建立子程序，隔離繼承的 Rush 設定（#70）。GWS 測試同時使用 common::isolated 或明確設定 RUSH_GWS_API_BASE，讓流量留在本機。

- 假 OAuth 服務與假 Google API 都在 loopback，用暫存 CA。
- 暫存 `HOME` 與 `GOOGLE_WORKSPACE_CLI_CONFIG_DIR`、假帳戶、假 token。keyring 用暫存 keychain 或 `file` 後端，不碰使用者的 keychain。
- `gcloud`、瀏覽器用替身程式。
- 不用真實帳戶，不對真實服務寫入。
- TDD：每個階段先提交失敗的測試。

## 與原版的比對方法

固定 gws 0.22.5。原版與 Rush 分別用乾淨的暫存目錄執行，C 和 en_US.UTF-8 各一次。比較 stdout、stderr、exit code、HTTP 請求序列，以及執行前後的檔案清單、內容和權限。寫入由兩邊各自對自己的假服務送出，不為比對重跑同一筆操作。

下列欄位本來就不固定，比較前正規化，清單寫在測試程式裡：

- multipart boundary、MIME boundary、`Date`、`Message-ID`
- 加密 nonce 與密文（改比解密後內容）、暫存檔名、OAuth 的 `state`、PKCE、埠號
- `+watch`、`+subscribe` 產生的資源後綴與檔名時間
- 原版因 hash map 或並行而順序不定的清單

難點是原版 `clap` 的 help 與參數錯誤文字，以及嵌在訊息裡的 Rust 函式庫錯誤文字。先逐字比對。做不到的項目逐條列出，交使用者決定。

## 安裝原版時的行為

| 情況 | 行為 |
|---|---|
| 支援的形式 | 走原生，不論有沒有原版 |
| 不支援的形式，有原版 | 交回原版 |
| 不支援的形式，沒有原版 | stderr 指出不支援的部分與需要原版 `gws`，exit 3（已實作，Refs [#43](https://github.com/chrischeng-c4/rush/issues/43)） |
| 有原版，但 Rush 無法非互動讀取憑證 | 交回原版 |
| `RUSH_EXTERNAL=1` | 一律原版（沒有原版時仍為 127） |

上述「不支援的形式，沒有原版」規則涵蓋直接執行、`--agent-prefix`、`zsh`/`bash`/`sh` shim、管線與命令替換；`command -v` 與非 Rush shell 的入口留待階段 f（[#43](https://github.com/chrischeng-c4/rush/issues/43)）其餘項目完成。

寫入一旦送出，任何情況都不再交回原版重做。

## 已決定

2026-12-18 使用者決定：

1. **加密相依。** 為 `gws` 加入經審查的 Rust 加密 crate，放寬「唯一相依 `libc`」。理由：macOS 據目前所知沒有公開的 C API 可做 AES-256-GCM，不自行實作加密。
2. **keychain 存取。** 與原版一樣讀 keychain，使用者授權一次。重新建置後可能再次詢問，階段 a 先用暫存 keychain 實測。
3. **解不開的憑證。** Rush 保留檔案並報錯，不照原版刪除。理由：避免 Rush 自身的解密缺陷刪掉使用者的登入。這是刻意的差異。

2026-12-31 使用者決定（階段 d，[#41](https://github.com/chrischeng-c4/rush/issues/41)）：

4. **guard 與 `gws` 寫入。** 階段 d 先不在 `src/guard.rs` 新增 `gws` 專屬阻擋規則，避免與未合併 PR #375 衝突；確保所有 `gws` 寫入路徑經過既有 guard 檢查並補測試驗證，若需要 `gws` 刪除阻擋規則另開後續 PR。
5. **Model Armor 失敗行為。** `--sanitize` 在 Model Armor API 失敗或無 token 時比照原版 0.22.5（fail-open：於 stderr 印出警告並保留原始回應），僅在 `MATCH_FOUND` 且 `mode=block` 時阻擋並回 exit 5。

## 待使用者決定

1. **Linux。** 目前 Linux 只有本機操作。建議先完成 macOS，Linux 另開議題。
2. **非 Rush shell 的入口。** 其他程式直接啟動 `gws` 時，需要一個名為 `gws` 的入口。建議只放在 Rush 的 shim 目錄，不蓋掉原版。
