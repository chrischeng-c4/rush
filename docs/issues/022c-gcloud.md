# 022c gcloud 擴充

[022 總表](022-google-cli.md) · P0 · 依賴 022b · 完整原生支援見 [040](040-gcloud-native.md)

## 範圍與設計

gcloud 594.0.1，沿用 [017](017-gcloud.md)。

延伸原有設定優先序及 gcloud_read。先支援 JSON，Storage ls 使用自己的文字格式。

## 進度與限制

保留 017。新增清單與 describe 支援 `--format=json`、`--format=yaml` 與下方投影子集，Run 區域查詢用 `--region`，GKE 可用設定中的 zone/region。`storage ls` 輸出文字。無法保證相容的旗標走外部。

- Compute 支援全域或單一 `--zones` 列舉及單筆 `--zone`。Builds 依 `--region`、設定及 global 選擇，預設每頁 20 筆、最多 50 筆。IAM 每頁上限 100 筆。
- Artifact Registry 支援單一 `--location`、設定值及跨區域列舉，保留 stderr 狀態訊息。全部區域目前逐一查詢，共用總時間限制。
- Logging 限 `/v2/entries:list` 的唯讀 POST，涵蓋位置參數篩選、`--limit`、`--order` 及 s/m/h/d 的單一 `--freshness`。預設降序查詢最近一天，已有 timestamp 時間條件或升序時不加預設篩選。

- 第三批支援 `sql instances`、`pubsub topics/subscriptions`、`functions`、`secrets`、`dns managed-zones`、`scheduler jobs` 的 list 與 describe。另有 `secrets versions list`、`ai models list`、`services list [--enabled|--available]`。Functions 支援單一區域與 `--v2`，Scheduler 要求 `--location`，Vertex AI 使用 `--region` 或設定。
- 不執行 Secret 內容存取、訂閱拉取或服務變更。受限清單命令定義在 [reads](../../src/gcloud/reads.rs) 與 [catalog](../../src/gcloud/reads/catalog.rs)。

### 分頁、排序、條件與上限

以 Cloud SDK 594.0.1 的多頁清單為準。命令層的 `--limit` 和 API 的每頁大小依服務分開處理。

| 清單 | 篩選、排序及上限 |
|---|---|
| `projects list` | 將驗證過的條件交給 Resource Manager。把 `projectId` 轉成 `id`，未指定生命週期時加入 `lifecycleState:ACTIVE`。先依上限取資料，再排序。每頁最多 500 筆。 |
| `iam service-accounts list` | 每頁最多 100 筆，先套用上限再做用戶端的篩選和排序。例子是第一筆停用狀態為 false、第二筆為 true 時，`--limit=1 --filter=disabled=true` 產生空清單。 |
| `compute instances list` | 分開處理 `maxResults` 和最終筆數。合併跨區清單時依 selfLink 去重。一般查詢會讀到第一筆超出上限的符合項目。排序需先收齊各頁。單一 `--zones` 和 `--filter` 合用時保留上游的伺服器條件改寫。 |
| `run services list` | 依服務名稱或指定欄位排序、篩選，再套用上限。這版 SDK 只取一次 Knative ServiceList。實測全域和指定區域皆未以額外的 `nextPageToken` 或 `metadata.continue` 續查。 |

四種清單都可用最多八個字串欄位的穩定排序，`~` 表示該欄降序，例如 `--sort-by='status,~name'`。Projects 支援 `projectId`、`id`、`name`、`projectNumber`、`lifecycleState`、`parent.id`、`parent.type` 與單層 labels，運算子為 `=`、`!=`、`:`。支援簡單萬用字元。其餘三種清單支援非數值 ASCII 字串與布林的 `=`、`!=`，英文字母不分大小寫。條件可以用單一種 `AND` 或 `OR` 串接最多八項。混合邏輯、括號、正規表示式、Compute 的 zone、machineType 或 selfLink 等特殊欄位回退。

`projects_filtered` 和舊的 `projects_list` 使用不同的 RPC 操作。較舊的 daemon 不會把有條件的查詢當成無條件的清單。IAM 和 Projects 的續頁依剩餘筆數縮小 pageSize。Compute 的用戶端仍會核對條件和上限。

### 讀取失敗與空清單

- 呼叫端明確提供 `CLOUDSDK_AUTH_ACCESS_TOKEN` 時，分命令處理 401、403、404、部分 429、ErrorInfo、資源名稱及驗證來源提示。其他登入來源保留原有錯誤處理與快取更新。未辨識的格式不得直接轉印未遮蔽的錯誤回應。
- SDK 會在一部分清單出錯時輸出空陣列或先前的頁面，並以狀態 1 結束。指定排序時要等全部資料，失敗時不印出未排序的列。Compute 逐區查詢的已測失敗形式會在 stderr 列出警告，保留成功列並以狀態 0 結束。空資料、沒有符合篩選條件的資料和查詢失敗分開驗證。
- GKE describe 的 404 會再列舉一次叢集，以第一個符合名稱的地區給建議。Artifact Registry 等待地區探索成功才顯示查詢範圍。Cloud SQL、Functions、Vertex AI、Logging 與 Storage 分別核對錯誤訊息。已測版本的重試和例外見 [022k](022k-verification.md#api-錯誤與空清單)。
- Projects 429 的詳細訊息只允許已知公開標頭和固定查詢。含游標、使用者條件或其他標頭時會保留可列印資料並改用精簡訊息。GKE 以 `ResponseError` 顯示限流錯誤。參見 [429 限流](022k-verification.md#429-限流)。

## 驗收

- [x] 保留 config get-value/get/list、auth print-access-token 及舊 GKE / Storage 測試。加入 51 頁與重複分頁 token 案例。
- [x] 第一批 projects list/describe、run services list/describe、container clusters describe、storage ls。
- [x] 第二批 compute instances list/describe、logging read、builds list/describe、artifacts repositories list、iam service-accounts list。
- [x] 第三批 sql、pubsub、functions、secrets 中繼資料、dns、scheduler、ai、services。
- [x] 第四批常用組合支援 `--project`、`--limit`、JSON 欄位選擇、`value(...)`、`csv(...)` 和 `csv[no-heading](...)`。支援上述四個群組的多欄字串排序與受限條件，Compute 的 `--flatten=networkInterfaces[]`。只在能完整渲染後輸出。
- [x] 預設表格涵蓋 `projects list`、`run services list`、`compute instances list`、`iam service-accounts list` 與 `services list`。支援 `table(...)`、`table[no-heading](...)`、簡單 label 及 `yaml(...)`。Projects、Compute、GKE 的部分 describe 可省略 YAML 旗標。長行折行、非單一網卡的預設表格、複雜格式與自訂輸出偏好保留原程式。
- [x] [錯誤與空資料回歸測試](../../tests/google/errors.rs) 核對兩個輸出串流、狀態、排序、空 CSV、合成權限錯誤、地區提示及後頁失敗。
- [ ] 更多伺服器端 filter、其他欄位型別、任意格式與 flatten。create、update、deploy、delete、IAM 變更交 022j。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- `tests/gcloud_parity.rs`、`tests/google/reads.rs` 驗證設定、認證、51 頁及重複游標。`scripts/google-cli-parity.py` 比對已安裝的 Cloud SDK。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 差分腳本共 148 種 gcloud 形式，145 種計時、3 種比對預期錯誤。預設表格、指定欄位及 YAML 另以中文專案名稱、VM 外部 IP 和 Cloud Run 部署資料核對。`sdk_default_table_yaml_and_custom_output_preferences` 驗證空結果、stderr 和自訂偏好回退。下一步擴充更多經驗證的篩選與格式。
- [多筆資料比對](../../scripts/google_cli_cloud.py) 使用合成的專案、VM、服務帳戶及 Cloud Run 服務。除了兩個輸出串流和退出碼，也逐頁比較路徑及篩選、分頁參數。修正了舊實作區分英文字母大小寫與過早篩選 IAM 回覆的差異。[Rust 測試](../../tests/google/cloud_filter.rs) 另驗證查詢字串、剩餘頁數及回退。
- 多筆清單包含 Projects 16 種、Compute 14 種、IAM 10 種及 Cloud Run 5 種。兩種語系各比對一次，再各量測 20 對，共 990 對均相符。加上原有 148 種後共 193 種 gcloud 形式。[逐項成本](../benchmarks/google-cli-022-cloud-rows.csv) 包含 daemon CPU 與用戶端的時間、RSS 和吞吐量。
