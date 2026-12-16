# 022c gcloud 擴充

[022 總表](022-google-cli.md) · P0 · 依賴 022b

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

## 驗收

- [x] 保留 config get-value/get/list、auth print-access-token 及舊 GKE / Storage 測試。加入 51 頁與重複分頁 token 案例。
- [x] 第一批 projects list/describe、run services list/describe、container clusters describe、storage ls。
- [x] 第二批 compute instances list/describe、logging read、builds list/describe、artifacts repositories list、iam service-accounts list。
- [x] 第三批 sql、pubsub、functions、secrets 中繼資料、dns、scheduler、ai、services。
- [x] 第四批常用組合支援 `--project`、`--limit`、JSON 欄位選擇、`value(...)`、`csv(...)` 和 `csv[no-heading](...)`。支援單欄字串排序（Projects、Compute、Run、IAM）、Compute、Run 與 IAM 的簡單相等篩選、Compute 的 `--flatten=networkInterfaces[]`。只在能完整渲染後輸出。
- [x] 預設表格涵蓋 `projects list`、`run services list`、`compute instances list`、`iam service-accounts list` 與 `services list`。支援 `table(...)`、`table[no-heading](...)`、簡單 label 及 `yaml(...)`。Projects、Compute、GKE 的部分 describe 可省略 YAML 旗標。長行折行、非單一網卡的預設表格、複雜格式與自訂輸出偏好保留原程式。
- [ ] 更完整的伺服器端 filter、多欄排序、任意格式與 flatten。create、update、deploy、delete、IAM 變更交 022j。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- `tests/gcloud_parity.rs`、`tests/google/reads.rs` 驗證設定、認證、51 頁及重複游標。`scripts/google-cli-parity.py` 比對已安裝的 Cloud SDK。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 差分腳本共 148 種 gcloud 形式，145 種計時、3 種比對預期錯誤。預設表格、指定欄位及 YAML 另以中文專案名稱、VM 外部 IP 和 Cloud Run 部署資料核對。`sdk_default_table_yaml_and_custom_output_preferences` 驗證空結果、stderr 和自訂偏好回退。下一步擴充更多經驗證的篩選與格式。
