# 022c gcloud 擴充

[022 總表](022-google-cli.md) · P0 · 依賴 022b

## 範圍與設計

gcloud 594.0.1，沿用 [017](017-gcloud.md)。

延伸原有設定優先序及 gcloud_read。先支援 JSON，Storage ls 使用自己的文字格式。

## 進度與限制

保留 017。新增清單與 describe 限 `--format=json`，Run 區域查詢用 `--region`，GKE 可用設定中的 zone/region。`storage ls` 輸出文字。無法保證相容的旗標走外部。

## 驗收

- [x] 保留 config get-value/get/list、auth print-access-token 及舊 GKE / Storage 測試。加入 51 頁與重複分頁 token 案例。
- [x] 第一批 projects list/describe、run services list/describe、container clusters describe、storage ls。
- [ ] 第二批 compute instances list/describe、logging read、builds list/describe、artifacts repositories list、iam service-accounts list。
- [ ] 第三批 sql、pubsub、functions、secrets 中繼資料、dns、scheduler、ai、services。
- [ ] 第四批 filter、format、flatten、sort-by、limit、project 常用組合。create、update、deploy、delete、IAM 變更交 022j。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- `tests/gcloud_parity.rs`、`tests/google/reads.rs` 驗證設定、認證、51 頁及重複游標。`scripts/google-cli-parity.py` 比對已安裝的 Cloud SDK。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 下一步擴充 Compute 與 Logging 的唯讀形式。
