# 022g YAML 子集與 Kustomize 渲染

[022 總表](022-google-cli.md) · P0 · 依賴 022a

## 範圍與設計

kustomize 5.8.3 及 kubectl kustomize 5.8.1 共用渲染引擎。

以受限的 YAML 型別和記錄順序解析本機檔案。完整檢查後才輸出。拒絕未驗證 YAML、路徑逸出、外掛與遠端來源。

## 進度與限制

本機資源、巢狀 base、namespace、images 與多份 YAML 共用 Rust 渲染器。名稱改寫限同一 namespace 的已驗證資源，會同步更新本機 Service、ConfigMap、Secret、ServiceAccount、PVC 引用。限制 16 層子目錄、1024 份檔案與總計 8 MiB 輸入。特殊 YAML、未驗證的資源或轉換、遠端和外掛保留原版。

## 驗收

- [x] 第一批 resources、多文件 YAML、namespace、images，core 的 StatefulSet 與 Service 範例。
- [x] 第二批本機多層 base/overlay、namePrefix、nameSuffix、labels（含 includeSelectors、includeTemplates）、commonAnnotations 與 replicas。
- [ ] 第三批 JSON 6902、Strategic Merge Patch、replacements、components。
- [ ] 第四批 configMapGenerator、secretGenerator、名稱雜湊與引用更新。遠端載入、Helm、外掛、edit 及進階轉換另驗。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- [core 範例](../../tests/fixtures/google/core-gke/SOURCE.md) 已用兩版上游產生相同 golden。`tests/google_cli.rs` 另測本機 overlay、重導向與 5,000 筆管線。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 下一步驗證 JSON 6902 patch 與其他資源引用。
