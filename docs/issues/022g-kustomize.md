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
- [x] 第三批 `patches` 支援 JSON 6902 的 add、replace、test、remove、純量 copy/move。支援 YAML literal patch 及本機 patch 檔。Strategic Merge 限已知的容器、環境變數、volume 和 volumeMount 名稱鍵，args 與 command 用新清單覆蓋。
- [x] 第三批本機 `components` 與 `replacements` 子集。Component 使用 v1alpha1，在上層資源集合執行。支援內嵌及檔案來源、以 kind 和 name 取單一資源、依欄位名稱或索引選陣列、純量、分隔符、索引與新增 map 欄位。
- [ ] regex selector、進階 Strategic Merge 指示、複合 replacement 及跨目錄元件。
- [x] 第四批 configMapGenerator、secretGenerator、名稱雜湊與引用更新。支援明列的 literals、envs、UTF-8 files，generatorOptions 的 labels、annotations、disableNameSuffixHash。
- [ ] 進階 generator 合併、二進位資料、遠端載入、Helm、外掛、edit 及進階轉換另驗。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- [core 範例](../../tests/fixtures/google/core-gke/SOURCE.md) 已用兩版上游產生相同 golden。`tests/google_cli.rs` 另測本機 overlay、重導向與 5,000 筆管線。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- [混合 patch 範例](../../tests/fixtures/google/patches/kustomization.yaml) 已比對兩個入口。只接受明確選取單一物件的目標。任何一步無法套用都會在輸出之前回退。
- [元件與欄位替換範例](../../tests/fixtures/google/components/kustomization.yaml) 驗證先套用元件，再用轉換後的 Service 名稱、標籤及設定值更新欄位。`components_and_replacements_use_the_parent_and_reject_partial_results` 驗證循環與越界檔案、選取失敗、欄位型別及失敗不輸出。
- [Generator 範例](../../tests/fixtures/google/generators/kustomization.yaml) 只使用假資料。兩版上游的雜湊以空字串作名稱欄位，見 [5.8.3 的 hasher](https://github.com/kubernetes-sigs/kustomize/blob/kustomize/v5.8.3/api/hasher/hasher.go)。重用 Rush SHA-256，驗證正規排序、HTML 字元、中文字與名稱引用。
- `mixed_resource_order_and_fixture_limits` 驗證 18 種資源的排序及重複套用大型註解的限制。多層 overlay 共用 8 MiB 複製預算。
