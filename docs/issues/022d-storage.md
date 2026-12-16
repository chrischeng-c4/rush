# 022d Cloud Storage 與 gsutil

[022 總表](022-google-cli.md) · P0 · 依賴 022b

## 範圍與設計

gsutil 5.38 與 gcloud storage 594.0.1。

移植 core storage-object 的 GCS 中繼資料、generation、分頁與錯誤處理。保留物件名稱原始斜線，依 CLI 分開處理前綴、delimiter、格式與計費專案。

## 進度與限制

`ls` 支援單一 bucket、物件或目錄。`stat` 與 `objects describe` 支援單一物件及 `#generation`。`gcloud storage buckets list` 及 `objects describe` 的 `--format=json` 和 `--raw` 分開處理欄位、時間與型別。自訂 Boto、非預設 universe、萬用字元及未支援的驗證設定均交回原 CLI。

## 驗收

- [x] 第一批 gsutil ls/stat、gcloud storage ls/objects describe。比對空結果、子目錄、特殊名稱、CRC32C、MD5、generation 與 404。
- [x] 驗證 .boto、BOTO_CONFIG、BOTO_PATH、SDK 傳遞憑證的優先序與不相容設定回退。
- [x] 第二批 gsutil ls -l、-lh、-r、-lr 及 du。核對縮排、容量、分層加總、順序、沒有符合項目和指定 generation。
- [ ] 第二批 hash 與萬用字元。第三批 cat、Range、串流與大型物件。
- [ ] 第四批 cp、mv、rsync、-m。rm、ACL、IAM、生命週期、版本管理交 022j。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- `tests/google/reads.rs` 與 `scripts/google-cli-parity.py` 比對本機 GCS 的完整列舉和時間、hash、物件 generation 與欄位排序。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 下一步擴大物件選擇、hash 及串流。
