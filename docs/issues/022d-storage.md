# 022d Cloud Storage 與 gsutil

[022 總表](022-google-cli.md) · P0 · 依賴 022b

## 範圍與設計

gsutil 5.38 與 gcloud storage 594.0.1。

移植 core storage-object 的 GCS 中繼資料、generation、分頁與錯誤處理。保留物件名稱原始斜線，依 CLI 分開處理前綴、delimiter、格式與計費專案。

## 進度與限制

目前只有 017 的 buckets list。兩個 CLI 在認證、排序、錯誤、萬用字元與輸出上有差異。

## 驗收

- [ ] 第一批 gsutil ls/stat、gcloud storage ls/objects describe。比對空結果、子目錄、特殊名稱、CRC32C、MD5、generation 與 404。
- [ ] 驗證 .boto、BOTO_CONFIG、BOTO_PATH、SDK 傳遞憑證的優先序與不相容設定回退。
- [ ] 第二批 ls -l/-r、du、hash、萬用字元。第三批 cat、Range、串流與大型物件。
- [ ] 第四批 cp、mv、rsync、-m。rm、ACL、IAM、生命週期、版本管理交 022j。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- 相容性證據待補，效能尚未量測。紀錄格式見 [共同驗收](022-google-cli.md#共同驗收)。
- 下一步先以假 GCS 服務比對列舉與單物件查詢。
