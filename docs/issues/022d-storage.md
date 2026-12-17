# 022d Cloud Storage 與 gsutil

[022 總表](022-google-cli.md) · P0 · 依賴 022b

## 範圍與設計

gsutil 5.38 與 gcloud storage 594.0.1。

移植 core storage-object 的 GCS 中繼資料、generation、分頁與錯誤處理。保留物件名稱原始斜線，依 CLI 分開處理前綴、delimiter、格式與計費專案。

## 進度與限制

`ls` 支援目前專案的 bucket 清單、單一 bucket、物件或目錄。`stat` 與 `objects describe` 支援單一物件及 `#generation`。`gcloud storage buckets list` 及 `objects describe` 的 `--format=json` 和 `--raw` 分開處理欄位、時間與型別。自訂 Boto、非預設 universe、多段萬用字元及未支援的驗證設定均交回原 CLI。

## 驗收

- [x] 第一批 gsutil ls/stat、gcloud storage ls/objects describe。比對空結果、子目錄、特殊名稱、CRC32C、MD5、generation 與 404。
- [x] 驗證 .boto、BOTO_CONFIG、BOTO_PATH、SDK 傳遞憑證的優先序與不相容設定回退。
- [x] 第二批 gsutil ls -l、-lh、-r、-lr 及 du。核對縮排、容量、分層加總、順序、沒有符合項目和指定 generation。
- [x] 本機單一檔案 `gsutil hash -m` 和 `-h`、`-q` 形式，16 KiB 分塊。非靜默模式限 1 MiB 以內，較大的檔案保留原版的週期進度輸出。
- [x] `gsutil ls` 和 `gcloud storage ls` 支援不帶 URL 列舉、單層 `*`、`?`、`[ab]`、`[0-9]`，以及 `**`、`**/*.txt` 等遞迴形式。兩者使用不同的 `-l`、`-r` 與容量顯示規則。支援 `gsutil du -h` 與 `gcloud storage ls --long --readable-sizes`。
- [ ] 預設 hash、CRC32C 檔案命令、跨多個 wildcard 層級、bucket 萬用字元。
- [x] 第三批 `gsutil cat` 支援單一物件、`-h`、`-r M-N`、`-r M-`、`-r -N` 與指定 generation。完整下載驗證 CRC32C。含 Content-Encoding、自訂加密、無法證明 generation 或完整性時保留外部執行。
- [x] 以本機 OAuth 模擬已驗證的 gsutil，區分 403、找不到 bucket、找不到物件及 `cat` 的前綴查詢。續頁失敗時保留已列出的物件，略過未完整的 TOTAL。一般和 `--raw` bucket 清單各自轉換已取得欄位，維持非零結束。
- [ ] 第四批 cp、mv、rsync、-m。rm、ACL、IAM、生命週期、版本管理交 022j。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- `tests/google/reads.rs` 與 `scripts/google-cli-parity.py` 比對本機 GCS 的完整列舉和時間、hash、物件 generation 與欄位排序。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 原版 5.38 在本機預設 hash 遇到 crcmod 的 `sys.maxint` 錯誤，未啟用該形式。比對 48 種 gsutil 與 36 種 gcloud storage 形式，兩種語系共 168 組相符。`storage_wildcards_expand_only_verified_levels_and_keep_page_order` 檢查多頁、Unicode、物件和前綴順序。`tests/google/media.rs` 驗證二進位、Range、斷線、部分失敗與管線。下一步擴大物件選擇。
