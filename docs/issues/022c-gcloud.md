# 022c gcloud 擴充

[022 總表](022-google-cli.md) · P0 · 依賴 022b

## 範圍與設計

gcloud 594.0.1，沿用 [017](017-gcloud.md)。

延伸原有設定優先序及 gcloud_read。先支援 JSON，Storage ls 使用自己的文字格式。

## 進度與限制

已有設定、取證、GKE clusters/node-pools 及 Storage buckets 的限定形式。原清單最多取 50 頁。

## 驗收

- [ ] 保留 config get-value/get/list、auth print-access-token 及舊 GKE / Storage 測試。加入 51 頁與重複分頁 token 案例。
- [ ] 第一批 projects list/describe、run services list/describe、container clusters describe、storage ls。
- [ ] 第二批 compute instances list/describe、logging read、builds list/describe、artifacts repositories list、iam service-accounts list。
- [ ] 第三批 sql、pubsub、functions、secrets 中繼資料、dns、scheduler、ai、services。
- [ ] 第四批 filter、format、flatten、sort-by、limit、project 常用組合。create、update、deploy、delete、IAM 變更交 022j。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- 相容性證據待補，效能尚未量測。紀錄格式見 [共同驗收](022-google-cli.md#共同驗收)。
- 下一步先修正分頁截斷，補第一批 API 與 CLI 相容測試。
