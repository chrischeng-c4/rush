# 040a gcloud 指令覆蓋表與後續階段順序建議

[040 規格](040-gcloud-native.md) · Epic [#391](https://github.com/chrischeng-c4/rush/issues/391)（階段 0）· 對照版本：Google Cloud SDK `594.0.1`

本文件記錄固定版本 SDK 594.0.1 的靜態指令清單、Rush 目前的原生覆蓋狀態、資料大小量測，以及階段 2 至 4 的建議順序與工作量比較。順序建議僅供參考，由維護者決定。

## 1. 產生方式與可重現性

工具在 [`examples/gcloud_coverage.rs`](../../examples/gcloud_coverage.rs)，共用程式與資料檔在 [`tests/gcloud_suite/`](../../tests/gcloud_suite/)。整個流程只使用 Rust 標準函式庫，**只讀檔，不執行 SDK 或 Python**。

- **輸入來源（固定版本）**：
  - 官方 macOS 套件 `google-cloud-sdk` 版本 `594.0.1`
  - 套件 tarball SHA-256：`2e51f02d41d0d5f405e64f4db55f75dbc71de0c92ee4172c67a3d418427775a1`
  - `data/cli/gcloud_completions.py` SHA-256：`93bc7772ff8eb600a1c00eeb495c0a2f311bafdcbba54ddd27bbeb0ea26e88c4`
  - 授權：Apache-2.0（原始 `LICENSE` 與修改聲明保留於 [`tests/gcloud_suite/LICENSE`](../../tests/gcloud_suite/LICENSE)）
- **讀取的 SDK 檔案**：
  1. `VERSION`：核對必須等於 `594.0.1`，不符即中止。
  2. `LICENSE`：保留原始授權文字。
  3. `data/cli/gcloud_completions.py`：SDK 建置期展開的靜態指令樹（`STATIC_COMPLETION_CLI_TREE`），提供 GA、beta、alpha 的公開指令路徑、16 個全域參數，以及每個公開指令的專屬參數與型別（`bool`、`value`、`dynamic`、`choices`）。同時計算其 SHA-256 記在 `metadata.tsv`。
  4. `lib/surface/**/*.yaml`（含 `_PARTIALS_: true` 對應的 `_partials/_<cmd>_<track>.yaml`）與 `lib/surface/**/*.py`：判斷每個 `(track, command)` 是宣告式 YAML 還是 Python 實作、宣告式指令是否引用 Python hook、以及唯讀標記（優先讀 SDK 的 `hints.read_only`，未標示時再依 Calliope 的 `command_type` 或 `base.ListCommand` / `DescribeCommand` / `CreateCommand` / `DeleteCommand` / `UpdateCommand` 判斷，無法確定時標為 `unknown`）。
  5. `gcloud_main.py` 定義的模組別名：`container hub` → `container fleet`、`bigtable tables` → `bigtable instances tables`、`compute migration` → `migration vms`。
- **隱藏指令**：除了 `gcloud_completions.py` 的公開指令之外，工具另掃描公開父群組底下非移除（不含 `is_removed=True`）的隱藏指令（例如 `config get-value`、`config config-helper`、`auth git-helper`、`auth docker-helper`），標為 `visibility=hidden`，在報表與公開指令分開統計。
- **排除項目**：`topic`（18 個說明主題，非執行指令）、無公開子指令的空群組目錄，以及 `preview`（810 個預覽指令，另記於此不混入 GA/beta/alpha）。
- **可重現性**：所有輸出以 `BTreeMap` 固定排序，連續執行兩次產生完全相同的位元組。

```sh
cargo run --example gcloud_coverage                              # 印出覆蓋摘要與資料大小
cargo run --example gcloud_coverage -- generate <sdk-root>       # 從解壓的 594.0.1 重建清單與狀態
cargo run --example gcloud_coverage -- refresh                   # 不需 SDK，依目前 rush 重算覆蓋狀態
```

## 2. 資料檔結構與大小量測

這一階段**不把任何覆蓋表資料放進 `rush` 執行檔**，其他指令的啟動成本與執行檔大小均為零增量。所有產出檔案放在 `tests/gcloud_suite/`：

| 檔案 | 內容 | 未壓縮大小 | gzip 壓縮後 |
|---|---|---:|---:|
| `ga.tsv` | GA 公開與隱藏指令清單（指令路徑、實作、hook、唯讀、可見性、參數） | 1,157,495 bytes (1.10 MiB) | 115,734 bytes (113.0 KiB) |
| `beta.tsv` | Beta 公開與隱藏指令清單 | 951,966 bytes (929.7 KiB) | 94,863 bytes (92.6 KiB) |
| `alpha.tsv` | Alpha 公開與隱藏指令清單 | 1,148,842 bytes (1.10 MiB) | 114,152 bytes (111.5 KiB) |
| `global_flags.tsv` | 16 個根層全域參數與型別 | 404 bytes | 274 bytes |
| `status.tsv` | 每個指令目前由 rush 原生、部分支援或未支援的狀態、路由與旗標覆蓋數 | 1,027,090 bytes (1,003.0 KiB) | 103,262 bytes (100.8 KiB) |
| `metadata.tsv` | SDK 版本、tarball SHA-256、`gcloud_completions.py` SHA-256、授權與檔案統計 | 406 bytes | 307 bytes |
| `LICENSE` | Google Cloud SDK 594.0.1 原始授權與 Apache-2.0 衍生資料聲明 | 1,747 bytes | 950 bytes |
| **合計** | **全部 7 檔（純清單 4 檔為 3.11 MiB / 317.4 KiB gzip）** | **4,287,950 bytes (4.09 MiB)** | **429,542 bytes (419.5 KiB)** |

供階段 2 與階段 3 規劃參考的 SDK 原始檔案規模（594.0.1，未放進 repo）：

| SDK 原始檔案 | 數量 | 未壓縮大小 |
|---|---:|---:|
| `data/cli/gcloud_completions.py` | 1 檔 | 8.09 MiB |
| `lib/surface/**/*.yaml`（宣告式規格） | 5,258 檔 | 10.94 MiB |
| `lib/surface/**/*.yaml`（Python sidecar） | 4,329 檔 | 397.3 KiB |
| `lib/surface/**/*.py` | 6,660 檔 | 19.90 MiB |
| `lib/googlecloudsdk/command_lib/`（共用指令與 hook） | — | 15.57 MiB |
| `lib/googlecloudsdk/api_lib/` | — | 8.78 MiB |
| `lib/googlecloudsdk/generated_clients/apis/` | 1,922 檔 | 120.86 MiB |

意義：單純的「指令樹＋參數清單」轉成壓縮資料後約數百 KiB，放進唯讀資料段（如 Lighthouse 的 `.z` 做法）對執行檔負擔有限；但階段 3 的宣告式引擎若要內嵌 API 請求規格，必須把 10.94 MiB YAML 與 120.86 MiB Discovery/client schema 精簡為最小呼叫表，不可整包塞進執行檔。

## 3. 覆蓋狀態核對機制（不靠手寫清單）

每個指令的覆蓋狀態分成三類，全部透過呼叫 `rush --agent-coverage`（直接呼叫 `src/gcloud.rs` 的 `gcloud::classify`，不啟動子程序、不連網）自動判斷：

| 狀態 | 定義 |
|---|---|
| `native` | `gcloud::classify` 接受該指令的預設形式（不需強制加 `--format=json`），且接受該指令清單中的**每一個**專屬參數與**每一個**全域參數（16 個） |
| `partial` | `gcloud::classify` 接受該指令至少一種合法形式（回傳 `in-process` 或 `daemon`），但尚未支援預設形式，或仍有專屬／全域參數會回退給原版 |
| `unsupported` | `gcloud::classify` 對該指令的所有探測形式皆回傳 `external`（交給原版） |

`tests/gcloud_coverage.rs` 的檢查包含四層：

1. **正向核對**：`status.tsv` 中標為 `native` 或 `partial` 的每一筆，都必須通過 `rush --agent-coverage` 確認實際分類為 `in-process` 或 `daemon`；標為 `native` 者還必須通過所有專屬與全域參數探測。
2. **反向核對**：`status.tsv` 中標為 `unsupported` 的項目，不得在 `rush --agent-coverage` 中實際被接收；若實作新增支援而未更新 `status.tsv`，測試失敗提醒執行 `refresh`。
3. **造假偵測測試**：單元測試刻意構造「把未支援指令標為 `partial`/`native`」與「把 `partial` 指令標為 `native`」的假狀態列，確認核對函式必報錯抓出「宣稱支援但實際交給原版」。
4. **執行期陷阱測試**：以暫存 `HOME`、`CLOUDSDK_CONFIG`、本機假 HTTP 服務、假 token（`CLOUDSDK_AUTH_ACCESS_TOKEN`）與放在 `PATH` 最前面的假 `gcloud` 陷阱腳本，實際執行已宣稱支援的 `in-process` 與 `daemon` 指令，確認沒有任何一次落入假 `gcloud`；同時對未支援指令確認會觸發假 `gcloud`，證明陷阱有效。

### 3.1 階段 0 起點覆蓋率（階段 1 合併前）

依目前 `src/gcloud.rs`（[017](017-gcloud.md)、[022c](022c-gcloud.md)、[022d](022d-storage.md)）：

- **GA 公開指令**：5,972 個中，`native` **0**、`partial` **37**、`unsupported` **5,935**。
- **GA 隱藏指令**：80 個中，`native` **0**、`partial` **1**（`config get-value`）、`unsupported` **79**。
- **Beta / Alpha**：目前全數 `unsupported`（0 個支援）。
- **全域參數**：16 個中目前支援 6 個（`--project`、`--account`、`--configuration`、`--billing-project`、`--format`、`--quiet`），其餘 10 個回退原版，因此現階段沒有任何指令達到 `native`。

目前 38 個 `partial` 指令（3 個 `in-process`、35 個 `daemon`）：

- `in-process`：`config get`、`config get-value`（hidden）、`config list`
- `daemon`：`auth print-access-token`、`projects list`、`projects describe`、`container clusters list`、`container clusters describe`、`container node-pools list`、`compute instances list`、`compute instances describe`、`run services list`、`run services describe`、`storage ls`、`storage buckets list`、`storage objects describe`、`builds list`、`builds describe`、`artifacts repositories list`、`iam service-accounts list`、`logging read`、`sql instances list`、`sql instances describe`、`pubsub topics list`、`pubsub topics describe`、`pubsub subscriptions list`、`pubsub subscriptions describe`、`secrets list`、`secrets describe`、`secrets versions list`、`dns managed-zones list`、`dns managed-zones describe`、`scheduler jobs list`、`scheduler jobs describe`、`ai models list`、`services list`、`functions list`、`functions describe`

（階段 1 的 #393 合併後，可用 `cargo run --example gcloud_coverage -- refresh` 自動反映新增的 `config`、`config configurations`、`auth` 與 `auth application-default` 指令。）

### 3.2 階段 1 工作 A（#395：`config` 寫入與 `configurations`）合併後現況

執行 `cargo run --locked --example gcloud_coverage -- refresh` 後：

- **GA 公開指令**：5,972 個中，`native` **0**、`partial` **45**（較 3.1 起點 +8）、`unsupported` **5,927**。
- **GA 隱藏指令**：80 個中，`native` **0**、`partial` **1**（`config get-value`）、`unsupported` **79**。
- **Beta / Alpha**：全數 `unsupported`（5,020 / 6,042）。
- **合計**：`native=0`、`partial=46`（11 個 `in-process`、35 個 `daemon`）、`unsupported=17,068`（`ga` 6,006 + `beta` 5,020 + `alpha` 6,042）。

新增的 8 個 `in-process` 指令（`is_supported_config_command` 已改為共用 `parse_config_args` 與子指令旗標／格式檢查，避免對未支援旗標誤報為 `native`）：

- `config set`（6/17）、`config unset`（6/17）
- `config configurations activate`（6/16）、`config configurations create`（7/17，含 `--activate`）、`config configurations delete`（6/16）、`config configurations describe`（7/17，含 `--all`）、`config configurations list`（6/19）、`config configurations rename`（7/17，含 `--new-name`）

這 8 個指令仍維持 `partial`，因為 16 個全域參數中尚有 10 個會交回原版（或以狀態 3 結束），且 `--installation`、`--filter`、`--limit`、`--sort-by` 尚未實作。

### 3.3 階段 1 工作 B（#397：`auth` 憑證與 token）合併後現況

執行 `cargo run --locked --example gcloud_coverage -- refresh` 後：

- **GA 公開指令**：5,972 個中，`native` **0**、`partial` **52**（較 3.2 +7）、`unsupported` **5,920**。
- **GA 隱藏指令**：80 個中，`native` **0**、`partial` **1**（`config get-value`）、`unsupported` **79**。
- **Beta / Alpha**：全數 `unsupported`（5,020 / 6,042）。
- **合計**：`native=0`、`partial=53`（18 個 `in-process`、35 個 `daemon`）、`unsupported=17,061`（`ga` 5,999 + `beta` 5,020 + `alpha` 6,042）。

新增的 7 個 `in-process` 指令（`auth::parse`／`Read::Token` 已收斂旗標與 `--filter` 檢查，不將未實作旗標計為支援）：

- `auth activate-service-account`（5/19，含 `--key-file`）
- `auth application-default print-access-token`（5/18，含 `--scopes`）
- `auth application-default revoke`（4/16）
- `auth application-default set-quota-project`（4/16）
- `auth list`（6/21，含 `--filter-account`、`--format`；`--filter` 僅接受 `status`/`account` 簡易條件）
- `auth print-identity-token`（5/20，含 `--audiences`）
- `auth revoke`（5/17，含 `--all`，不與位置參數並用）

既有 `daemon` 指令 `auth print-access-token` 同步移除未使用的 `--billing-project`（4/17）。

## 4. 與 040 v0.1 第 2 節近似數字的差異

| 項目 | 040 v0.1 近似值 | 階段 0 覆蓋表（公開） | 差異說明 |
|---|---:|---:|---|
| GA 指令總數 | 6,284 | 5,972（另 80 隱藏） | 扣除 `@base.Hidden`／`is_removed=True` 與僅在 alpha/beta 父群組下的指令，並補上 `gcloud_main.py` 的模組別名 |
| GA Python 實作 | 3,771 | 3,566 | 同上；且部分混合指令依 track 區分實作 |
| GA 宣告式 YAML | 2,513 | 2,406（純 YAML 1,926、含 hook 480） | 補讀 `_PARTIALS_: true` 並展開 `_partials/`，同時把引用 Python hook 的 480 個獨立標示 |
| GA + beta + alpha | 7,920 | 不重複路徑 7,265（跨 track 共 16,915 筆） | 7,920 是 `lib/surface` 全部非底線檔名（含約 800 個隱藏與移除指令）；覆蓋表依 track 展開公開指令 |
| `compute`（GA） | 935（769 Py） | 907（732 Py / 175 YAML，65 含 hook） | 扣除已移除與隱藏指令，加上 `compute migration` 別名 9 個 |
| `container`（GA） | 313（295 Py） | 421（393 Py / 28 YAML，14 含 hook） | `gcloud_main.py` 將 `container fleet` 另掛為 `container hub`（131 個）；不含別名為 290 個 |
| `run`（GA） | 72（60 Py） | 63（51 Py / 12 YAML，12 含 hook） | 扣除隱藏與僅 beta/alpha 指令；12 個宣告式指令全數含 Python hook |

## 5. 階段 2 至 4 的建議順序與工作量比較（待維護者決定）

以下依 [017](017-gcloud.md) 實測用量（`auth print-access-token` 29%、`config get-value` 27%、`container node-pools` 7%、`container clusters` 6%、`storage buckets` 6%）、一般開發與維運情境，以及 594.0.1 覆蓋表的結構數據，整理各階段與各指令群組的相對工作量與建議順序。**不含時間估計**，實際順序與範圍由維護者決定。

### 5.1 階段 2（通用引擎）建議拆解順序

階段 2 是階段 3（宣告式引擎）與階段 4（Python 群組）的共同地基，建議依相依順序分四塊推進：

| 建議順序 | 模組 | 涵蓋範圍 | 工作量與複雜度評估 |
|---:|---|---|---|
| 1 | 全域旗標與不支援錯誤 | 補齊 16 個根旗標解析（含 `--verbosity`、`--impersonate-service-account`、`--flags-file`、`--user-output-enabled`、`--help`、`--version`）與 `gcloud version` / `info` | 低：旗標固定、邏輯集中，完成後既有指令與 `--version` 可在無原版下運作 |
| 2 | 說明文字與指令樹資料 | 把精簡後的指令樹、參數定義與 `brief` 壓縮嵌入唯讀資料段，實作 `--help` 與群組列表 | 中：需先量測壓縮後執行檔增量與啟動成本（040 第 5 節），確保非 gcloud 指令零額外成本 |
| 3 | 通用格式與篩選（擴充 `src/gcloud/output`） | 補齊 `--format`（`table`、`value`、`csv`、`json`、`yaml`、常用 projection 函式）、`--filter`、`--flatten`、`--sort-by`、`--page-size`、`--limit`、`--uri` | 中高：Calliope 的 projection / filter 語法邊界多，需大量對照測試避免靜默算錯 |
| 4 | 資源名稱解析與長時間作業（LRO）等待 | 統一解析 `projects/.../locations/...`、`--region`/`--zone`/`--location` 預設值，以及通用 LRO polling 與 `--async` | 中：所有寫入與部署指令共用，提早定型可避免階段 3、4 重複實作 |

### 5.2 階段 3（宣告式指令引擎）建議切入點

GA 宣告式指令共 2,406 個，但**結構上分成兩層**：

- **第一批（純 YAML，1,926 個，無 Python hook）**：只需實作一套通用宣告式執行器（讀取預先編譯的 request collection、HTTP method、資源參數、分頁與 LRO 規則），即可一次涵蓋約 32.3% 的 GA 指令。高純度宣告式群組包括 `iam`（119 個中 105 個純 YAML）、`network-services`（108 中 105）、`oracle-database`（106 中 103）、`gemini`（87 全純 YAML）、`apihub`（82 中 75）、`network-security`（74 中 63）、`network-connectivity`（70 中 59）、`deploy`（32 全純 YAML）。
- **第二批（含 Python hook，480 個）**：每個 hook 都需逐一移植（依 040 第 5 節，未實作 hook 的指令視為不支援）。建議不要為了覆蓋率平均移植全部 480 個，而是**只優先移植高用量群組的 hook**（例如 `artifacts` 30 個、`pubsub` 23 個、`iam` 14 個、`container` 14 個、`run` 12 個、`scheduler` 8 個、`builds` 6 個），其餘低頻群組留到階段 5。

工作量比較：通用宣告式執行器本身屬於「一次投入、大量覆蓋」的中高工作量；將 5,258 份 YAML 與對應 Discovery 路徑離線編譯為精簡資料表是核心設計點（原始 schema 合計超過 130 MiB，必須只抽取實際用到的 endpoint 與欄位型別）。

### 5.3 階段 4（常用 Python 指令群組）建議順序與工作量比較

下表整理日常開發、CI/CD 與 coding agent 最常使用的 GA 群組，列出 594.0.1 的指令數、實作組成、唯讀／寫入比例與專屬參數總數，作為工作量比較依據：

| 建議順序 | 群組 | GA 指令數 | Python | 宣告式（含 hook） | 唯讀 / 非唯讀 | 參數項目數 | 相對工作量與建議理由 |
|---:|---|---:|---:|---:|---:|---:|---|
| 1 | `projects` + `services` + `iam`（核心讀取與權限） | 195 | 73 | 122（14） | 70 / 125 | 949 | **低–中**：`iam` 多數由階段 3 宣告式涵蓋；`projects`（12）與 `services`（25）體積小、為所有 GCP 操作前置依賴 |
| 2 | `container`（GKE 核心，先排除 `container fleet`/`hub`） | 421（核心 290） | 393 | 28（14） | 165 / 256 | 2,661 | **高（但核心子集為中）**：017 用量第三（`node-pools` 7% + `clusters` 6% = 13%）；日常高頻集中在 `clusters`、`node-pools`、`get-credentials`（寫 kubeconfig），可先做核心子集，再補 `fleet`/`hub`（131 個） |
| 3 | `storage` | 86 | 86 | 0 | 38 / 48 | 609 | **中高**：017 用量第五（6%），全為 Python；`cp`/`rsync`/`cat`/`rm`/`buckets`/`objects` 涉及串流、斷點續傳、平行上傳與雜湊校驗，但已有 [022d](022d-storage.md) 基礎可沿用 |
| 4 | `run` | 63 | 51 | 12（12） | 27 / 36 | 816 | **中–中高**：現代部署最常用之一；`services deploy` 參數多（含原始碼建置整合與流量切換），其餘 `services`/`jobs`/`revisions` 結構規整 |
| 5 | `builds` + `artifacts` | 137 | 74 | 63（36） | 49 / 88 | 915 | **中**：常與 `run`、`container` 搭配（`builds submit`/`log`、`artifacts docker`/`repositories`）；`artifacts` 約半數為宣告式 |
| 6 | `secrets` + `logging` + `pubsub` | 141 | 109 | 32（23） | 58 / 79 | 783 | **低–中**：`secrets`（23，含 `versions access`、建立與更新）、`logging`（53，`read`/`write`/`sinks`）與 `pubsub`（65，一半宣告式）指令數少、API 單純，除錯與 agent 維運高頻使用 |
| 7 | `sql` + `functions` + `scheduler` + `dns` | 163 | 148 | 15（8） | 58 / 87 | 1,189 | **中**：皆已有 022c 唯讀基礎；`functions deploy` 與 `sql instances create/patch/connect` 複雜度較高，其餘 CRUD 單純 |
| 8 | `compute` | 907 | 732 | 175（65） | 359 / 538 | 5,562 | **極高（全體最大單一群組）**：占 GA 指令 15.2%、專屬參數 16.1%；建議拆成兩批——先做日常核心（`instances`、`disks`、`firewall-rules`、`networks`/`subnets`、`addresses`、`ssh`/`scp` 外部程式包裝），長尾資源（負載平衡器細節、TPU、sole-tenancy 等）移至階段 5 |
| 9 | `kms` + `bigtable` + `spanner` + `ai` + `monitoring` + `billing` | 364 | 255 | 109（33） | 141 / 223 | 1,890 | **中–高（視實際需求選做）**：多為特定產品線指令，且有相當比例為宣告式；可依實際使用紀錄決定納入階段 4 或延至階段 5 |

**決策建議（交由維護者確認）**：

1. **階段 1 之後的 0.10.0 切點**：若 0.10.0 目標是「不裝原版即可完成登入與日常查詢」，完成階段 1 再加上階段 2 第 1 項（`--version`、全域旗標、清楚的狀態 3 錯誤）已可獨立交付。
2. **寫入同意方式**：依 040 第 7 節，階段 4 進入任何雲端資源寫入前，需先決定採逐項同意或整批同意（比照 `gh`/`glab`）。
3. **階段 4 的分批切法**：`compute`（907 個）與 `container fleet`/`hub`（131 個）體積遠大於其他常用群組，建議拆出高頻核心子集先交付，其餘長尾歸入階段 5，避免單一群組卡住整個階段 4。
4. **`bq` 與 `gsutil`**：維持 040 第 1 節待決狀態，不影響上述階段 2–4 的順序。
