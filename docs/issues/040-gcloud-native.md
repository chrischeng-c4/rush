# 040 gcloud 完整原生支援

**版本 0.1 · 2027-01-01 · P0**　GitHub epic [#391](https://github.com/chrischeng-c4/rush/issues/391) · 本文件 [#392](https://github.com/chrischeng-c4/rush/issues/392) · [索引](README.md)

本文件是規格與設計。工作項目、順序、驗收條件和進度只記在 GitHub。

## 1. 範圍

2027-01-01 維護者決定：裝了 Rush 之後，`git`、`gh`、`glab`、`gcloud`、`gws` 都不用再裝。`gcloud` 因此成為「不重寫整套 CLI」的例外，和 [024](024-gws-native.md)、[026](026-gh-glab-native.md)、[028](028-git-native.md) 相同。理由是不必安裝原版；CPU 節省不是判斷依據。

- 對照版本固定為 Google Cloud SDK 594.0.1，和 [022c](022c-gcloud.md) 相同。換版本另開 issue。
- 平台以 macOS 為準。Linux 繼續使用原版。
- 原版會啟動的外部程式仍由 Rush 啟動，不重寫，例如 `ssh`、`docker`、瀏覽器。
- SDK 附帶的 `bq`、`gsutil` 是否也要完整支援，等維護者決定。已有的 `gsutil` 子集維持不變。

## 2. 規模

以下數字由階段 0 的覆蓋表工具（`examples/gcloud_coverage.rs`）直接讀取固定版本 Google Cloud SDK 594.0.1 的 `data/cli/gcloud_completions.py` 與 `lib/surface/` 產生，沒有執行 SDK。詳細的欄位、資料大小、現況核對與階段 2–4 建議順序見 [040a](040a-gcloud-coverage.md)。

| 項目 | 正式版（GA） | Beta | Alpha |
|---|---:|---:|---:|
| 公開指令數 | 5,972 | 4,969 | 5,974 |
| 其中以 Python 實作 | 3,566 | 3,228 | 3,575 |
| 其中是宣告式 YAML（純 YAML） | 1,926 | 1,350 | 1,900 |
| 其中是宣告式 YAML（含 Python hook） | 480 | 391 | 499 |
| 唯讀 / 非唯讀 / 未標示（依 SDK `hints.read_only` 與基底類別） | 2,531 / 3,336 / 105 | 2,039 / 2,866 / 64 | 2,572 / 3,278 / 124 |
| 公開群組下的隱藏指令（如 `config get-value`） | 80 | 51 | 68 |
| 公開指令專屬參數項目數 | 34,646 | 28,454 | 34,144 |

跨 GA、beta、alpha 的不重複公開指令路徑為 7,265 個（`track × 指令` 共 16,915 筆），另有 16 個全域參數。SDK 的 `topic`（18 份說明主題）與 `preview`（810 個預覽指令）不計入上表。

**與 v0.1 近似值的差異。** 先前只掃描 `lib/surface` 檔名得到 GA 6,284（Python 3,771、YAML 2,513）、全部 7,920，與覆蓋表相差的原因有四項：

1. **隱藏與已移除指令**：`lib/surface` 內有約 800 個 `@base.Hidden` 或 `@base.Deprecate(is_removed=True)` 指令（例如 `meta`、`saas-runtime`、`compute instances move`），只看檔名會計入 GA，實際公開指令樹不含它們。
2. **父群組的發行階段限制**：部分子指令自己的 `.yaml` 寫了 `GA`，但上層群組 `__init__.py` 只開放 `ALPHA` 或 `BETA`；以 SDK 建置期展開的 `gcloud_completions.py` 核對後不再誤算進 GA。
3. **模組掛載別名**：`gcloud_main.py` 透過 `AddModule` 將 `container fleet` 另掛為 `container hub`（GA 多 131 個）、`bigtable instances tables` 另掛為 `bigtable tables`（11 個）、`migration vms` 另掛為 `compute migration`（9 個），所以 `container` GA 實際是 421 個（393 Python + 28 宣告式），而非先前只看目錄得到的 313 個。
4. **宣告式指令細分**：2,406 個 GA 宣告式指令中，有 480 個引用 Python hook，純 YAML 引擎能直接執行的是 1,926 個（約占 GA 公開指令 32.3%，而非先前籠統估計的四成）。

常用群組（GA 公開指令）仍多半以 Python 實作：`compute` 907 個中 732 個、`container` 421 個中 393 個、`run` 63 個中 51 個（其餘 12 個宣告式指令也全部帶有 Python hook），`storage`（86）、`sql`（87）、`logging`（53）、`secrets`（23）、`auth`（14）、`config`（10）全部都是 Python。所以只做宣告式引擎不夠，常用群組必須另外實作。

用量（2026-12-13，14 天 411 次，見 [017](017-gcloud.md)）：`auth print-access-token` 29%、`config get-value` 27%，其次是 GKE（`container node-pools` 7%、`container clusters` 6%）與 Storage（`storage buckets` 6%）的查詢。

## 3. 現況

- 已原生的讀取、格式和篩選見 [022c](022c-gcloud.md)，Storage 見 [022d](022d-storage.md)。
- 登入依賴原版。沒有明確 token、快取也沒有命中時，daemon 執行 `gcloud auth print-access-token` 取得 token，見 [022h](022h-credentials.md)。
- 沒有原版時，`config get-value` 與 `config list` 可用；`auth list`、`projects list`、`run services list`、`compute instances list` 和 `--version` 都是 `command not found`（rush 0.9.5，空的 `HOME`）。
- 寫入、部署和互動形式交給原版。

## 4. 設定與登入

### 4.1 檔案

沿用原版的 `~/.config/gcloud`，並遵守 `CLOUDSDK_CONFIG`。兩邊可以共用同一份登入。

| 檔案 | 內容 |
|---|---|
| `configurations/`、`active_config` | 設定與目前使用的組合 |
| `credentials.db` | SQLite，長期憑證 |
| `access_tokens.db` | SQLite，短期 token 的快取 |
| `application_default_credentials.json` | ADC |
| `legacy_credentials/<帳號>/` | 給舊工具用的憑證 |

讀寫 SQLite 的做法在階段 1 決定。建議 `dlopen` 系統的 `libsqlite3`，和 `libcurl` 的做法相同，不新增 crate。要驗證和原版同時寫入時的鎖定。

### 4.2 登入方式

| 方式 | 需要 OAuth client |
|---|---|
| 已有的原版登入 | 否，更新 token 時使用憑證裡記錄的 client |
| `auth activate-service-account` 存入的服務帳戶金鑰 | 否 |
| `GOOGLE_APPLICATION_CREDENTIALS`（只用於 ADC） | 否 |
| `CLOUDSDK_AUTH_ACCESS_TOKEN` | 否 |
| `gcloud auth login`（瀏覽器） | 是 |

**CLI 帳號和 ADC 是兩套獨立的身分，不得互相代替。** `GOOGLE_APPLICATION_CREDENTIALS` 只是 ADC 檔案的位置，內容不一定是服務帳戶金鑰。

| 指令 | 使用的身分 |
|---|---|
| 一般讀取、`auth print-access-token` | 依序是 `CLOUDSDK_AUTH_ACCESS_TOKEN`、目前設定的 CLI 帳號 |
| `auth application-default …` | 只用 ADC |

- CLI 帳號 A、ADC B、明確 token C 同時存在時，一般讀取用 C；拿掉 C 後用 A；任何情況都不用 B。
- 沿用 [022h](022h-credentials.md) 的規則：明確 token 被拒時不重送，也不換身分。只有 Rush 自己快取的 token 被拒時，才以同一設定與帳號更新一次。
- 切換帳號、更新或撤銷之後，daemon 記憶體和 `access_tokens.db` 裡的舊 token 不得再用於讀取。
- token 可以存在的位置只有原版相容的憑證檔，以及 daemon 的記憶體。授權碼、access token、refresh token、ID token、client secret 和私鑰都不得出現在記錄、trace、統計或錯誤訊息。
- 憑證檔、暫存檔與 SQLite 的旁檔（`-journal`、`-wal`、`-shm`）的權限不得比原版寬。更新中斷後，舊憑證仍可使用，原版也能讀取。

瀏覽器登入的安全條件：

- 使用 PKCE（S256）。回呼的 `state` 必須和這次請求相同，每次登入重新產生。
- 只監聽本機回環位址和隨機的連接埠，收到一次有效的回呼後就關閉，並有逾時。
- 取消、逾時、`state` 不符或換 token 失敗時，不改動任何既有的憑證和設定。

### 4.3 OAuth client（2027-01-01 維護者決定：A）

Google 不提供動態註冊，瀏覽器登入一定要有預先註冊的 client。

- **A（採用）：Rush 註冊自己的 client。** GCP 專案名稱是 Rustation，由維護者建立。和 2026-12-20 對 `gh`、`glab` 的決定一致，同意畫面顯示的是 Rush 的名稱。代價：使用敏感或受限範圍而沒有通過驗證的 app 會出現警告，並有 100 個新使用者的上限；公司帳號的管理員也可能封鎖它。`cloud-platform` 屬於哪一類還沒查到官方說明，註冊時要在同意畫面的設定頁確認。
- **B：沿用原版的 client。** 不需註冊，但同意畫面會顯示 Google 的名稱，使用者無法分辨是誰要求權限。不建議。
- **C：使用者自備 client。** 和 `gws` 現在相同，可以當 A 的備案。

`gws` 也需要 client。兩者可以放在同一個 GCP 專案，但範圍不同，建議各用一個 client，並先確認驗證和使用者上限是否以專案計算。

#### 桌面型 client 與 PKCE 下是否仍需 `client_secret`（2027-01-01 查核官方文件）

- **官方文件結論：**
  1. [OAuth 2.0 for Desktop Apps](https://developers.google.com/identity/protocols/oauth2/native-app) 明確指出桌面應用程式屬於公開用戶端（public client），無法保密，並將 PKCE（S256）列為建議（Rush 第 4.2 節則自行規定必用 S256）；在「Step 5: Exchange authorization code for refresh and access tokens」與「Refresh an access token」兩個端點參數表中，皆將 `client_secret` 標示為 **Optional**，官方範例 HTTP POST 請求亦省略 `client_secret`。
  2. [Manage OAuth Clients](https://support.google.com/cloud/answer/6158849) 說明公開用戶端（原生應用程式）無法安全保存密鑰，且自 2025 年起新建 client 的 `client_secret` 只在建立當下可見一次，並明文禁止把 client secret 寫進程式碼或版本控制系統。
  3. [Using OAuth 2.0 to Access Google APIs](https://developers.google.com/identity/protocols/oauth2) 提到建立已安裝應用程式憑證時仍會產生 `client_id` 與（某些情況下的）`client_secret`，並加註在桌面情境中該值不具機密性。
  4. [OAuth API Verification FAQs](https://support.google.com/cloud/answer/9110914) 指出 OAuth 同意畫面、範圍審核與未驗證 app 的 100 名使用者上限皆以 **GCP 專案**為單位。因此 `gcloud` 與 `gws` 若放在同一個 Rustation 專案，會共用同意畫面、驗證狀態與 100 人上限。
- **建立 Rustation client 後必須實測的風險：** 雖然官方文件將 `client_secret` 標示為 Optional，但 Google Cloud Console 建立 **Desktop app** 型態的 client 時仍會附帶產生一個 `client_secret`，且實務上 `https://oauth2.googleapis.com/token` 過去對附有 secret 的 Desktop client 在省略 `client_secret` 時曾回傳 `400 invalid_request ("client_secret is missing.")`。維護者建立完 Rustation 專案與桌面型 client 後，必須依 [Rustation OAuth client 建立指南](../gcloud-oauth-setup.md) 實測一次「純 PKCE、不送 `client_secret`」的授權碼換發與 refresh 流程；若 Google 實機仍強制要求 `client_secret`，因本專案不得將任何密鑰寫入 repo，需由維護者決定改採本機設定／`--client-id-file` 或其他方案。
- **與原版 `gcloud`／ADC 函式庫的相容性：** 原版 SDK 594.0.1 使用的 `google.oauth2.credentials.Credentials.from_authorized_user_info` 檢查 `credentials.db` 與 `application_default_credentials.json` 必須存在 `"client_secret"` 鍵（值可為空字串 `""`）。Rush 在未配置 `client_secret` 時，憑證 JSON 會寫入 `"client_secret": ""`，送往 `token` 端點時則只在 `client_secret` 非空時才附加該欄位。
- 維護者建立 Rustation 專案、同意畫面與桌面型 client 的逐步說明見 [docs/gcloud-oauth-setup.md](../gcloud-oauth-setup.md)。


### 4.4 階段 1 工作 A：設定、組態、版本與不支援形式

範圍涵蓋 `gcloud config`（`get`、`get-value`、`set`、`unset`、`list`）、`gcloud config configurations`（`list`、`create`、`activate`、`describe`、`rename`、`delete`）、沒有原版時的 `gcloud --version`／`version`，以及所有尚未原生支援形式的分流與錯誤回報。所有設定讀寫都在用戶端行程內以 `in-process` 執行，不增加其他指令的啟動成本。

- **共用寫入介面（`src/gcloud/config_write.rs`）。** 供工作 A 與工作 C（登入後寫入 `core/account`）共用：
  - `set_property(config_dir: &Path, configuration: Option<&str>, section: &str, property: &str, value: &str) -> Result<(), ConfigError>`
  - `unset_property(config_dir: &Path, configuration: Option<&str>, section: &str, property: &str) -> Result<(), ConfigError>`
  - 以及具名組態的 `list_configurations`、`create_configuration`、`activate_configuration`、`describe_configuration`、`rename_configuration`、`delete_configurations`。
  - 未指定 `configuration` 且 `active_config` 不存在或為空時，比照 SDK 594.0.1 自動建立 `default` 組態（`configurations/config_default` 與不含尾端換行的 `active_config`）。對 `NONE` 寫入回報唯讀錯誤；對不存在的具名組態回報不存在錯誤。
  - 更新設定檔時以 `config_sentinel` 上的 `flock` 保護並透過同目錄暫存檔原子替換（寫入完成並 `sync_all` 後才 `rename`，失敗時刪除暫存檔），避免並發寫入或中斷破壞原檔，並更新 `config_sentinel` 的時間戳記；權限沿用原版（一般設定檔依 umask，保留既有檔案權限，不放寬既有權限）。
  - 值中含單一 `%` 時依 SDK `parsers._EscapePercentSign` 轉義為 `%%`，讀取時還原，與 Python `ConfigParser` 互通；拒絕含 CR、LF 或 NUL 的值。
- **寫入前的本機驗證（對照 SDK 594.0.1 `core/properties/validators.py`、`types.py`、`sections/*.py`）：**
  - 所有驗證都在取得 `config_sentinel` 鎖、建立 `default` 組態與寫入任何位元組**之前**執行；驗證失敗時原設定檔一個位元組都不變，首次失敗也不建立 `active_config`、`configurations/` 或 `config_sentinel`，並以 exit 1 輸出與原版相同的 `ERROR: (gcloud.config.set) Invalid value for property [...]` 訊息。
  - 涵蓋 SDK 594.0.1 全部 12 類 validator 與 20 個 `choices` 屬性：`ProjectValidator`（`core/project`，依原版 `_VALID_PROJECT_REGEX` 實際行為，包含接受純數字專案編號如 `123456789101`、舊式開頭為數字的 ID 如 `123-legacy` 及網域前綴如 `google.com:my-proj`，並拒絕不符合正規表示式的值）、`BooleanValidator`（100 個布林屬性，接受 `true/1/on/yes/y/false/0/off/no/n/''/none`）、`EndpointOverrideValidator`（200 個 `api_endpoint_overrides/*`）、`StorageGrpcEndpointOverrideValidator`（`api_endpoint_overrides/storage_grpc`）、`AccessPolicyValidator`、`AccessContextManagerOrganizationValidator`、`IntegerValidator`（`>= 0`，對齊 Python `int()` 接受前後空白）、`PositiveIntegerValidator`（`> 0`，同上）、`BuildTimeoutValidator`（整數秒或 ISO 8601 duration 且 `> 0`）、`HumanReadableByteAmountValidator`（11 個 `storage/*` 大小／門檻屬性）、`ExistingAbsoluteFilepathValidator`（3 個憑證／憑證檔路徑屬性）、`UserAgentHeaderValueValidator`（2 個 `metrics/*` 屬性），以及所有 20 個列舉 `choices` 屬性（如 `proxy/type`、`run/platform`、`core/format`、`storage/check_hashes` 等）。
  - **刻意與 SDK 594.0.1 不同之處：**
    - **原版會連線檢查的部分（不發出網路請求、絕不為了驗證而啟動原版 `gcloud`）：** `surface/config/set.py` 呼叫的 `WarnIfSettingProjectWithNoAccess`（查專案存取權與環境標籤）、`WarnIfSettingNonExistentRegionZone`（查 Compute region/zone）、`WarnIfSettingUniverseDomainWithNoDescriptorData`（抓 universe descriptor）皆僅產生警告且離線時略過，Rush 直接略過這些網路警告，不影響寫入。本機可完成的驗證（如上述全部 validator 與 `choices`）一律依原版實際行為執行。
    - `gcloud --version`（與 `-v`、`version`）：`PATH` 有原版時交給原版以顯示實際安裝的元件版本；沒有原版時輸出 `Google Cloud SDK 594.0.1` 與 `rush <版本>`（exit 0，並支援 `--format=json`）。
- **不支援的形式（見第 6 節）：**
  - `RUSH_EXTERNAL=1` 一律交給原版（沒有原版時仍為 127）；`RUSH_TOOL_STRICT=1` 維持回傳 125。
  - 其餘在送出任何請求之前判斷：`PATH`（或帶 `/` 的 `argv0`）有可執行的原版 `gcloud` 時交給原版一次；沒有原版時在 stderr 輸出 `rush: gcloud: <具體指令或參數原因> is not supported natively and requires the original gcloud`、stdout 為空並以 exit 3 結束（與 `gws` 一致）。
  - 終端機輸出（見第 9 節）：`PATH` 沒有原版時，已支援的讀取在 stdout 為終端機時仍於原生路徑執行；遇到需要原版終端機格式或尚未支援的選項時以狀態 3 說明原因。`PATH` 有原版時維持交給原版。
  - 環境變數覆寫警告對機密屬性（`client_secret`、`password`、`api_key`、`gs_xml_secret_access_key`）與 token 樣式一律遮蔽，避免出現在 stderr。
- **分派接點：** `src/gcloud.rs` 保留 `auth` 與 `login` 的獨立分派入口，以及 daemon 不可用時的用戶端讀取接點，讓工作 B（憑證與 `auth`）和工作 C（瀏覽器登入）可直接接入而不影響設定與既有讀取路徑。

### 4.5 階段 1 工作 B：憑證存放、Token 更新與 Auth 指令

範圍涵蓋 `credentials.db`、`access_tokens.db`、`application_default_credentials.json`、`legacy_credentials/` 的相容讀寫，token 取得與更新（已存登入、服務帳戶金鑰、`GOOGLE_APPLICATION_CREDENTIALS`），`auth` 與 `auth application-default` 指令，以及既有讀取（含 daemon 與 [#345](https://github.com/chrischeng-c4/rush/issues/345)）全面改用 Rush 自己取得的 token。

- **共用存放介面（`src/gcloud/store.rs`）。** 供工作 B 與工作 C（瀏覽器登入後寫入憑證與 ADC）共用，只從絕對路徑 `dlopen("/usr/lib/libsqlite3.dylib")` 存取 SQLite（不新增 crate；僅在存取憑證時載入，不增加其他指令的啟動成本）：
  - `store::Store::open(config_dir: &Path) -> Result<Store, StoreError>`
  - `accounts(&self) -> Result<Vec<String>, StoreError>`、`credential(&self, account: &str) -> Result<Option<Json>, StoreError>`、`save_credential(&self, account: &str, cred: &Json) -> Result<(), StoreError>`、`remove(&self, account: &str) -> Result<(), StoreError>`
  - `access_token(&self, account: &str) -> Result<Option<CachedToken>, StoreError>`、`save_access_token(&self, account: &str, token: &str, expiry: i64) -> Result<(), StoreError>`（另提供 `save_cached_token`、`remove_access_token` 與 ADC 讀寫輔助 `adc_path`、`read_adc`、`write_adc`、`remove_adc`）
  - 表格結構與 Google Cloud SDK 594.0.1 完全相同：`credentials(account_id TEXT PRIMARY KEY, value BLOB)` 與 `access_tokens(account_id TEXT PRIMARY KEY, access_token TEXT, token_expiry TIMESTAMP, rapt_token TEXT, id_token TEXT, regional_access_boundary TEXT, regional_access_boundary_expiry TIMESTAMP)`，`token_expiry` 使用 Python `sqlite3` `PARSE_DECLTYPES` 相容的 UTC `YYYY-MM-DD HH:MM:SS` 格式。
  - **鎖定與權限。** 建立資料庫前先以 `0o600` 建立空檔（目錄 `0o700`），SQLite 使用預設 rollback journal 與 `busy_timeout = 5000` 及 `BEGIN IMMEDIATE` 序列化寫入；覆寫既有檔案時沿用原有權限且不寬於 `0o600`，暫存檔建立起即使用目標權限，`-journal` 等旁檔亦限制為 `0o600`。資料庫檔案是唯讀時回報錯誤，不自動改權限（刻意與原版不同）。
- **憑證寫入原則：「先檢查、固定順序、失敗不自動復原」。**（依 [#393 決策](https://github.com/chrischeng-c4/rush/issues/393#issuecomment-8306661055)，取代先前的快照與復原機制，同時適用於 #397 的 `activate-service-account`、`revoke`、`application-default revoke` 與 #401 的 `auth login`、`application-default login`。）
  - **採用此設計的理由：**
    - 與原版一致：原版 SDK `ActivateCredentials`、`Store`、`Revoke` 失敗時皆不自動復原。
    - 不會弄丟既有登入：使用中的帳號 `core/account` 最後才改，失敗時既有登入與其他帳號維持不變。
    - 原版不認得 Rush 的鎖：改用跨程序鎖加自動復原仍需保留整套比對與復原程式，維護成本高且無法與原版互斥，因此不採用。
  - **原版 SDK 594.0.1 的實際行為（量測結果）：**
    起始狀態：同一帳號已有舊憑證，使用中的是另一個帳號。

    | 情況 | 狀態 | 留下的結果 |
    |---|---:|---|
    | activate，設定檔不能寫 | 1 | 新憑證、新 token、legacy 檔都留著；`core/account` 不變 |
    | activate，legacy 位置不能建立 | 1 | 新憑證、新 token 留著；`core/account` 不變 |
    | activate，`credentials.db` 寫入失敗 | 1 | 舊憑證和 legacy 檔不變，新 token 已寫入 |
    | activate，`access_tokens.db` 被鎖住 | 0 | 只有警告；其餘完成，舊 token 還在 |
    | revoke，legacy 目錄不能寫 | 1 | 兩個資料庫的資料已刪除，檔案還在 |
    | revoke，legacy 目錄不能檢查 | 0 | 兩個資料庫的資料已刪除，檔案還在，沒有說明 |

    註：使用者憑證向 Google 撤銷（`revoke` 會先清 `core/account` 再向 Google 撤銷）僅讀原始碼確認，沒有對真實 Google 實測。
  - **量測重做方法（升級 SDK 版本時可重跑）：**
    - 使用 `third_party/ported/google-cloud-sdk-594.0.1/ORIGIN` 記錄的官方壓縮檔，執行前先核對 sha256；需要 Python 3.10 以上。
    - 僅使用暫存 `HOME` 與 `CLOUDSDK_CONFIG`、自行產生的假金鑰，以及只監聽 `127.0.0.1` 的假 token 服務；以 `CLOUDSDK_AUTH_TOKEN_HOST` 與金鑰的 `token_uri` 指向假服務。
    - 資料庫寫入失敗須以 SQLite trigger 或另一連線持有 `EXCLUSIVE` 鎖製造；將資料庫檔案設成唯讀無效，因為原版會自行改回可寫。
  - **步驟 0 檢查（不建立、不修改任何檔案，失敗則回狀態 1、零網路請求、不開瀏覽器）：**
    - 目標組態存在、不是 `NONE`、讀得懂，`core/account` 與 `core/project` 的值有效，設定檔所在目錄可寫。
    - `credentials.db`、`access_tokens.db` 與它們的目錄可寫；還不存在時檢查最近的上層目錄。
    - `legacy_credentials/<account>/` 可檢查與寫入，且已知檔名（`singlestore_bq.json`、`private_key.p12`、`adc.json`、`.boto`）的位置不是目錄。
    - 使用 `--update-adc` 或 ADC 指令時，ADC 所在目錄可寫。
    - `login` 在開瀏覽器前先檢查共用位置；取得帳號後、步驟 1 前再檢查該帳號的 legacy 目錄。
    - **只有 `NotFound` 算不存在。** 整個 `store.rs`（含讀取 `accounts`、`credential`、`access_token`、`read_adc`）不得以 `is_file()`／`exists()` 把權限或路徑錯誤當成不存在，一律回報路徑並回狀態 1。
    - 已知檔名若是符號連結，只移除或取代連結本身，不動它指向的檔案；不使用 `remove_dir_all`，不觸碰未記錄的檔案、子目錄或符號連結。
  - **寫入順序（`activate` 與 `login` 共用 `store.rs` 單一函式）：**
    1. 向 Google 換發（不取鎖）；失敗回狀態 1，本機不變。
    2. 步驟 1：取更新鎖，刪除該帳號的舊 token 快取；失敗回狀態 1，憑證與設定不變。
    3. 步驟 2：寫 `credentials.db`；失敗回狀態 1，舊憑證仍可用，下次使用時重新換 token。
    4. 步驟 3：legacy（移除過期的 `singlestore_bq.json`、`private_key.p12`，再寫 `adc.json`、`.boto`）；失敗回狀態 1，憑證已存，使用中的帳號不變。
    5. 步驟 4（僅 `--update-adc`）：寫 ADC；失敗回狀態 1，憑證已存，舊 ADC 與使用中的帳號不變。
    6. 步驟 5：呼叫 `config_write::set_properties` 一次寫入 `core/account` 與（若有）`core/project`（`--no-activate` 略過）；失敗回狀態 1，憑證已存，兩個設定皆維持原值。
    7. 步驟 6：寫新 token 快取並放開鎖；失敗回**狀態 0 加警告**，下次使用時重新換 token。
    - 步驟 1 之後不論成功或失敗都清 daemon token 快取。補救指令印出實際帳號（非使用中組態時加 `--configuration`）：步驟 1、2 排除原因後重跑；步驟 3、4 已可 `gcloud config set account <帳號>`（補齊檔案則 `activate` 重跑、`login` 加 `--force`）；步驟 5 執行 `gcloud config set account <帳號>`（有專案時再 `gcloud config set project <專案>`），不需重新登入。
  - **寫入順序（`revoke`）：**
    - 步驟 0：檢查所有目標帳號（失敗回狀態 1，不向 Google 撤銷，本機不變）。
    - 步驟 1：向 Google 撤銷（僅使用者憑證；失敗回狀態 1，本機不變）。
    - 步驟 2：取更新鎖，刪除 token 快取（失敗回狀態 1，憑證與設定仍在）。
    - 步驟 3：刪除 `credentials.db` 的資料列（失敗回狀態 1，憑證與設定仍在）。
    - 步驟 4：刪除 legacy 的已知檔案；目錄空了才以 `remove_dir` 移除（失敗回狀態 1，憑證已移除，列出留下的路徑）。
    - 步驟 5：若是使用中的帳號，清 `core/account`，放開鎖（失敗回狀態 1，憑證已移除，提示 `gcloud config unset account`）。
    - 步驟 2–5 失敗時訊息一定說明 Google 端是否已撤銷，且步驟 2 後必清 daemon 快取。多帳號或 `--all` 在失敗的帳號停下，列出已完成與未處理的帳號。`application-default revoke` 先檢查 ADC 能否刪除，再向 Google 撤銷，最後刪檔。
  - **鎖與限制。** 共用既有的 `.rush_token_refresh.lock`（`0o600`、`flock`），不新增鎖檔。`activate`、`login`、`revoke` 只在本機寫入期間取鎖；換發、撤銷與等待瀏覽器時不取。順序固定為「先 `.rush_token_refresh.lock`，再 `config_sentinel`」。token 更新與 `print-identity-token` 取得鎖後必須重讀 `credentials.db` 與 `access_tokens.db`。快取仍有效的讀取不取鎖，成本不變。**接受的限制：** 原版 `gcloud` 不認得這個鎖，Rush 與原版同時寫同一帳號時，每一列、每個檔案以最後寫入者為準（與兩個原版同時執行相同）。
  - **刻意與原版不同：** 檢查在換發／撤銷／開瀏覽器前完成；先刪舊 token 再寫憑證；`revoke` 最後才清 `core/account`；`revoke` 留下已知檔案時回狀態 1；`revoke` 不刪 legacy 目錄裡的未知檔案；資料庫唯讀時回報錯誤不自動改權限。
- **Token 取得、跨程序更新與身分隔離（`src/gcloud/token.rs`）。**
  - 一般 CLI 讀取與 `auth print-access-token` 僅依序使用 `CLOUDSDK_AUTH_ACCESS_TOKEN`、目前設定的 CLI 帳號（`credentials.db` + `access_tokens.db`），絕不退而使用 ADC 或 `GOOGLE_APPLICATION_CREDENTIALS`。
  - `auth application-default …` 僅使用 ADC（`GOOGLE_APPLICATION_CREDENTIALS` 優先，其次 `<config_dir>/application_default_credentials.json`），絕不使用 CLI 帳號。
  - 送出憑證（refresh token、JWT、授權碼）的主機清單固定為 HTTPS 的 `oauth2.googleapis.com`、`accounts.google.com`，以及 `www.googleapis.com` 的 `/oauth2/v3/token` 與 `/oauth2/v4/token`；憑證 JSON 內的 `token_uri` / `revoke_uri` 不在清單內就在送出前拒絕，且不跟隨轉址。access token 只送往 `*.googleapis.com`。測試用的假服務只接受本機回環位址，且僅由明確的測試環境變數開啟，憑證檔不能自行指定。
  - 多個程序同時更新同一帳號的 token 時，以設定目錄下的 `.rush_token_refresh.lock`（`0o600`、`flock`）序列化：取得鎖後重讀 `credentials.db` 與 `access_tokens.db`，若已有未過期（剩餘壽命 > 300s）的 token 直接沿用，避免重複換發與互相覆蓋。
  - 錯誤分類明確區分：未登入（`NoActiveAccount` / `NoCredentials`）、憑證被撤銷或需重新認證（`invalid_grant` / `Revoked`）、OAuth/伺服器拒絕（`RefreshFailed`）、網路/傳輸失敗（`Network`），絕不回報為「不支援」；`external_account`、`impersonation` 等尚未支援的類型以狀態 3 說明。所有錯誤、記錄、trace 與統計皆遮蔽 token、refresh token、ID token、client secret 與私鑰。
- **Auth 指令（`src/gcloud/auth.rs`）。**
  - `auth list`、`auth revoke`、`auth activate-service-account`、`auth print-access-token`、`auth print-identity-token`，以及 `auth application-default` 的 `print-access-token`、`revoke`、`set-quota-project`。寫入 `core/account` / `core/project` 共用工作 A 的 `config_write::set_properties` / `unset_property`。
- **既有讀取與 daemon（含 [#345](https://github.com/chrischeng-c4/rush/issues/345)）。**
  - daemon RAM 快取保留 `CachedToken.expiry`，有效期限取「15 分鐘」與「token 到期前安全餘裕」較早者，過期絕不回傳；切換帳號、更新或撤銷後立即失效。
  - daemon 不再依賴啟動外部 `gcloud auth print-access-token` 取證，改由 Rush 直接讀取設定目錄的 `credentials.db` / `access_tokens.db` 並自行更新 token；daemon 不可用時，用戶端亦可在行程內直接完成相同的讀取流程。

### 4.6 階段 1 工作 C：瀏覽器登入與共用 OAuth 流程

範圍涵蓋 `gcloud auth login`、`gcloud auth application-default login` 的原生瀏覽器與無瀏覽器登入流程，以及與 `gws` 共用的 OAuth 基礎模組。

- **共用 OAuth 模組（`src/google/oauth.rs`）：** 從 `src/google/workspace/login.rs` 抽出 PKCE（S256）、`state` 隨機產生、本機回環（`127.0.0.1` 與 `::1` 同埠監聽與回呼解析）、逾時與訊號取消（`SIGINT`/`SIGTERM`/`SIGHUP`）、URL query 編解碼、表單編碼（`application/x-www-form-urlencoded`）與 `base64_url`。`gws auth login` 改呼叫共用模組，行為與現有測試維持完全不變。
- **OAuth client 集中位置：** Rush 自己的 `gcloud` client ID 集中定義在 `src/gcloud/login.rs` 的單一常數（`RUSH_OAUTH_CLIENT_ID`），目前留空待維護者建立 Rustation client 後填入。絕不使用 Google 原版 `gcloud` 的 client，亦不得將任何 `client_secret` 寫入程式碼庫。未設定 client 時（且未提供 `--client-id-file` 或測試覆寫），不送出網路請求也不修改本機狀態，而在 stderr 清楚說明原因與替代方式（提供 `--client-id-file`、使用 `auth activate-service-account` 或 `CLOUDSDK_AUTH_ACCESS_TOKEN`）。
- **寫入與檢查策略（與第 4.5 節相同，「先檢查、固定順序、失敗不自動復原」）：**
  - **步驟 0（開瀏覽器與送出網路請求前）：**
    - `auth login`：先檢查 `credentials.db`、`access_tokens.db`（以及 `--update-adc` 時的 ADC 路徑與目錄）可寫（`Store::check_common_write_targets`），`--activate` 時檢查目標組態存在、不是 `NONE`、可寫且 `--project`（若有）有效（`config_write::check_target_config_writable`），並一律檢查共用的 `legacy_credentials` 父目錄可檢查／可寫（`check_legacy_parent_writable`，拒絕一般檔案等非目錄阻礙）。若指定 `[ACCOUNT]` 已知帳號，一併先檢查該帳號的 `legacy_credentials/<account>/`（`Store::check_legacy_write_targets`）；否則在換發取得 email 後、進入步驟 1 前檢查。任何檢查失敗立即回狀態 1、不開瀏覽器、零網路請求、不建立或修改任何檔案。
    - `application-default login`：先檢查 ADC 檔案不是目錄且其上層目錄可寫（不觸碰 `credentials.db`、`access_tokens.db` 或組態）。
  - **步驟 1–6（`auth login` 共用 `store::Store::store_activated_credential`）：**
    - 刪除 `run_flow` 自行維護的寫入順序，直接呼叫 `store::Store::store_activated_credential`（與 `activate-service-account` 共用同一個寫入函式），固定順序為：1. 取 `.rush_token_refresh.lock` 刪舊 token 快取 → 2. 寫 `credentials.db` → 3. 寫 `legacy_credentials/<account>/` → 4. `--update-adc` 時寫 ADC → 5. `--activate` 時呼叫 `config_write::set_properties` 一次寫入 `core/account` 與（若有）`core/project` → 6. 盡力寫入新 token 快取（失敗為狀態 0 加警告）。
    - 步驟 1 之後不論成功或失敗都呼叫 `auth::invalidate_daemon_cache` 清除 daemon RAM 快取；即使 OAuth 回應沒有 `expires_in`，步驟 1 仍已刪除該帳號舊 token 快取，不會再用舊 token。
    - 中途失敗不做自動復原；錯誤訊息說明已完成步驟、未完成步驟與補救指令（印出實際帳號，非使用中組態時加 `--configuration`；步驟 3、4 補齊檔案需加 `--force`，步驟 5 執行 `gcloud config set account <帳號>`／`project <專案>` 不需重新登入）。
- **`gcloud auth login`：**
  - 支援 `[ACCOUNT]`、`--brief`、`--force`、`--activate` / `--no-activate` / `--do-not-activate`、`--enable-gdrive-access`、`--update-adc`、`--no-launch-browser`、`--no-browser`、`--remote-bootstrap=<URL>`、`--client-id-file=<FILE>`，以及全域 `--project`、`--account`、`--configuration`、`--quiet` / `-q`。
  - 階段 1 尚未支援的形式（`--cred-file`、`--login-config`、`--billing-project`、與 `--update-adc` 併用的 `--add-quota-project-to-adc`、未知旗標、自訂代理／CA／SSL 驗證／API endpoint override／非預設 universe domain，涵蓋環境變數與目前組態 INI）皆在開瀏覽器與送請求前依第 6 節判定：有原版交給原版一次，無原版回狀態 3。缺值旗標（如 `--account --unknown-flag`）與未搭配 `--update-adc` 的 `--add-quota-project-to-adc` 回狀態 2。
  - 已有同帳號有效憑證且未加 `--force` 時會沿用（僅接受欄位完整的憑證，讀取錯誤回狀態 1）；沿用時若加 `--update-adc` 仍會先更新 ADC（並檢查 `GOOGLE_APPLICATION_CREDENTIALS` 提醒）再決定是否更新 `core/account`。
  - 預設流程：監聽本機隨機回環埠、使用 PKCE（S256）與每次重新產生的 `state`，印出授權 URL 並於 macOS 嘗試開啟瀏覽器；瀏覽器完成頁僅顯示中性的無樣式英文提示（已收到回呼，請回終端機查看結果），不在換發與寫入前宣稱登入成功。收到單次有效回呼後立即關閉監聽器，向 `https://oauth2.googleapis.com/token`（不跟隨轉址，與第 4.5 節共用同一套端點與傳輸限制）換取 token，驗證 `cloud-platform` scope 與帳號 email（若有指定 `[ACCOUNT]` 須一致），再交由 `store_activated_credential` 寫入（憑證 JSON 內 `token_uri` 一律保留原本 HTTPS Google URL）。
  - 無瀏覽器流程：`--no-launch-browser` 不自動開啟瀏覽器，仍以本機回環監聽並支援在終端機直接貼回包含 `code` 與 `state` 的回呼 URL（避免依賴僅限 Google 原版 client 的 `sdk.cloud.google.com/authcode.html`）；`--no-browser` 與 `--remote-bootstrap` 對照原版雙機輔助流程，由遠端印出帶 PKCE（S256）與 `state` 的 bootstrap 指令；輔助端僅接受合法的授權參數並要求 `code_challenge_method=S256`，確認預設為否（`--quiet` 亦取消），完成後將 SDK 格式的 `https://localhost:<port>/?state=...&code=...` 僅印到 stderr（stdout 為空），原端核對 `state` 後完成換發。**等待方式差異：** 本機回環監聽受逾時限制；`--no-browser` 等待人工貼回時與原版相同以互動輸入等待（可由 `SIGINT`/`SIGTERM`/`SIGHUP` 或 EOF 取消）。
- **`gcloud auth application-default login`：**
  - 支援 `[ACCOUNT]`、`--client-id-file=<FILE>`、`--scopes=<SCOPES>`、`--no-launch-browser`（僅限未同時指定 `--client-id-file`；兩者併用時依 SDK 在授權前拒絕並提示改用 `--no-browser`）、`--no-browser`、`--remote-bootstrap=<URL>` 與共用旗標。
  - 階段 1 不在 `application-default login` 期間自動寫入 `quota_project_id`（需要時請另外執行 `gcloud auth application-default set-quota-project <PROJECT>`）；`--disable-quota-project` 與 `--billing-project` 依第 6 節判為不支援（有原版交給原版一次，無原版回狀態 3）。
  - 指定 `[ACCOUNT]` 且未指定 `--scopes`、既有 ADC 已是同一帳號有效憑證時，會沿用而不重新授權或覆寫；未指定 `[ACCOUNT]`、僅要求並獲准 `cloud-platform` 且回應無 email（`id_token` 與 `userinfo` 皆無）時仍可寫入 ADC（省略 `account` 欄位）。設定 `GOOGLE_APPLICATION_CREDENTIALS` 時會先警告預設 ADC 不會取代該來源並詢問是否繼續。
  - 未設定內建 OAuth client 時，stderr 只建議 ADC 可用的替代方案（`--client-id-file`、`GOOGLE_APPLICATION_CREDENTIALS`），不建議僅限 CLI 的 `CLOUDSDK_AUTH_ACCESS_TOKEN`。
  - 預設請求 `openid`、`userinfo.email`、`cloud-platform`、`sqlservice.login`；若 `--scopes` 未包含 `cloud-platform` 則依原版拒絕。
  - 只寫入 `<config_dir>/application_default_credentials.json`（權限 `0o600`、原子寫入），絕不寫入 `credentials.db`、不更新 `core/account`，確保 CLI 帳號與 ADC 兩套身分完全隔離。
- **安全性與錯誤分類：**
  - 取消、逾時、瀏覽器回傳 `error=`、`state` 不符、帳號不符、未同意 `cloud-platform`、換發失敗或網路錯誤時，不改動任何既有憑證或設定。
  - 明確區分「未設定 OAuth client」、「登入被拒／憑證無效／取消／逾時」與「網路錯誤」，絕不回報為「不支援」。
  - 授權碼、`code_verifier`、access token、refresh token、ID token 與 `client_secret` 絕不出現在記錄、trace、統計或錯誤訊息；token 請求只送往允許的主機（debug 測試經 `RUSH_GCLOUD_OAUTH_BASE` 指向本機回環位址）。
## 5. 架構

1. **指令樹。** 由工具從固定版本的 SDK 產生指令、參數與說明的資料，連同版本和雜湊記錄下來。執行時不需要 SDK。放進執行檔前先量測大小與啟動成本；其他指令的啟動成本不得增加。
2. **通用引擎。** 共用參數、資源名稱、分頁、`--format`、`--filter`、`--flatten`、`--sort-by`，以及等待長時間作業。沿用 `src/gcloud/output`。
3. **宣告式指令。** 由引擎依資料執行。引用 Python hook 的指令要逐一實作 hook，還沒實作的視為不支援。
4. **Python 指令。** 依用量逐組實作。
5. **執行位置。** 短的讀取沿用 daemon。登入、上傳下載、長時間作業和 daemon 不可用時在用戶端行程執行，和 `gws` 相同。

## 6. 不支援的形式

在送出任何請求之前判斷。

- 有原版：交給原版一次。
- 沒有原版：在 stderr 說明哪個指令或參數還不支援，以狀態 3 結束，和 [024](024-gws-native.md) 一致。
- 登入失敗、token 更新失敗和網路錯誤不是「不支援」，要照實說明。

## 7. 寫入

- 每個有副作用的操作最多送出一次。送出後結果不明時回報可能已完成，不重送，也不交給原版重跑。查詢進度，以及分段上傳中依協定確認後續傳，不算重送。
- 刪除和改變公開權限的指令，guard 必須看得到。原版的確認提示與 `--quiet` 的行為相同。
- **階段 1 的範圍**（維護者 2027-01-01 決定支援登入，並把 gcloud 列為 0.10.0 必做）：`config set`、`unset`，`config configurations` 的 create、activate、rename、delete，以及 `auth` 與 `auth application-default` 的 login、revoke、activate-service-account、set-quota-project。它們只改本機的設定與憑證；revoke 另外會向 Google 撤銷該憑證。這不代表同意任何雲端資源的寫入。
- 雲端資源的寫入適用[路線圖第 4 節規則 11](../roadmap.md#4-每個內建命令與回退的規則)：每個寫入要有維護者的決定。是否和 `gh`、`glab` 一樣改為整批同意，在階段 4 之前決定。

## 8. 授權

SDK 的原始碼是 Apache-2.0（個別第三方檔案另有授權），可以參考和移植。移植的程式與由 SDK 產生的資料要保留來源、版本和授權聲明。

## 9. 驗證

- 覆蓋率以指令和參數計算，由階段 0 的覆蓋表決定，不以命中率代替。
- 對照用的原版放在獨立的暫存目錄，不安裝到系統。
- 只用本機假服務、假 token 和暫存 `HOME`，不使用真實帳戶或專案。
- 確認 token 只送往允許的主機，第 4.2 節列出的機密也不出現在記錄、trace、統計或錯誤訊息。
- 每個階段都在用戶端和 daemon 的 `PATH` 都沒有原版的環境執行一次，並確認沒有嘗試啟動原版。

階段 1 另外必須通過：

- 用假 OAuth 服務完成登入後，直接讀取假 API，不預設 `CLOUDSDK_AUTH_ACCESS_TOKEN`，也不預先放入 token。
- 涵蓋 [017](017-gcloud.md)、[022c](022c-gcloud.md)、[022d](022d-storage.md) 已支援的每一類讀取，包含 GKE、Storage、Logging 的唯讀 POST、分頁與格式。
- 涵蓋冷啟動、token 過期、切換帳號與撤銷，並分別在有 daemon 和沒有 daemon 時執行。
- 終端機輸出：沒有原版時，上述讀取在終端機也要能執行。和管線輸出不同的地方（例如表格寬度、分頁程式）如果還沒支援，要說明原因並以狀態 3 結束。
- 不支援、登入失敗和網路失敗各有測試，訊息和狀態分得清楚。

## 10. 階段

| 階段 | 內容 | 完成後可以做什麼 |
|---|---|---|
| 0 | 規格、覆蓋表 | |
| 1 | 設定與登入（[#393](https://github.com/chrischeng-c4/rush/issues/393)） | 不裝原版也能登入、取 token，並使用現有的讀取 |
| 2 | 通用引擎 | 說明、格式和篩選完整 |
| 3 | 宣告式指令 | 約四成的 GA 指令 |
| 4 | 常用的 Python 指令，含寫入與部署 | 日常工作不需要原版 |
| 5 | 其餘指令、beta、alpha | |
| 6 | 移除對原版的依賴 | 在沒有原版的機器上驗收 |

每個階段結束時由維護者決定是否繼續。2027-01-01 的排程：維護者決定列為 0.10.0 必做（[決定](https://github.com/chrischeng-c4/rush/issues/391#issuecomment-8274108959)、[#390](https://github.com/chrischeng-c4/rush/issues/390#issuecomment-8274109273)），並優先進行。0.10.0 要做到哪個階段還沒決定，先做階段 1。
