# 022g YAML 子集與 Kustomize 渲染

[022 總表](022-google-cli.md) · P0 · 依賴 022a

## 範圍與設計

kustomize 5.8.3 及 kubectl kustomize 5.8.1 共用渲染引擎。

以受限的 YAML 型別和記錄順序解析本機檔案。完整檢查後才輸出。拒絕未驗證 YAML、路徑逸出、外掛與遠端來源。

## 進度與限制

本機資源、巢狀 base、namespace、images 與多份 YAML 共用 Rust 渲染器。名稱改寫限同一 namespace 的已驗證資源，會同步更新本機 Service、ConfigMap、Secret、ServiceAccount、PVC 引用。限制 16 層子目錄、1024 份檔案與總計 8 MiB 輸入。特殊 YAML、未驗證的資源或轉換、遠端和外掛保留原版。

### 多行字串與產生器

- 只有本機 Kustomize 支援 `|`、`|-`、`|+` 的 literal block，輸入先按縮排讀取內容，再辨別外部的註解和文件分界。保留內部的 `#`、`---`、UTF-8 與換行。kubeconfig 仍使用原來較嚴格的 YAML 子集。折疊式、明確縮排指示、前置空行和尾端空格等未驗證型態保留原版。
- 輸出依 Kubernetes 的數字順序排列鍵名（例如 `config2` 在 `config10` 前）。會引用具有特殊含義的數字、時間或文件標記字串。`a1e5` 與 `a10` 同時出現時，上游實測順序可能不同，這類混用字母和數字的歧義保留回退。
- ConfigMap 的非 UTF-8 檔案以 Base64 放進 `binaryData`，Secret 的檔案都以 Base64 放進 `data`。只包含二進位的 ConfigMap 依兩版上游行為，在雜湊中使用空字串代表缺少的 `data`。合法 UTF-8 但帶 NUL 的 ConfigMap 交回原版。
- 產生器可指定 `options`，區域 labels、annotations 覆蓋同名預設值。`immutable` 或 `disableNameSuffixHash` 在本層全域或個別啟用即生效。`behavior: merge` 或 `replace` 只允許唯一對應的同型別、名稱與 namespace。兩者都承接 labels 和 annotations，只有 merge 保留未指定的 data。先前無雜湊的資源仍無雜湊。二進位合併、複雜額外欄位和不確定的名稱對應保留上游。

## 驗收

- [x] 第一批 resources、多文件 YAML、namespace、images，core 的 StatefulSet 與 Service 範例。
- [x] 第二批本機多層 base/overlay、namePrefix、nameSuffix、labels（含 includeSelectors、includeTemplates）、commonAnnotations 與 replicas。
- [x] 第三批 `patches` 支援 JSON 6902 的 add、replace、test、remove、純量 copy/move。支援 YAML literal patch 及本機 patch 檔。Strategic Merge 限已知的容器、環境變數、volume 和 volumeMount 名稱鍵，args 與 command 用新清單覆蓋。
- [x] 第三批本機 `components` 與 `replacements` 子集。Component 使用 v1alpha1，在上層資源集合執行。支援內嵌及檔案來源、以 kind 和 name 取單一資源、依欄位名稱或索引選陣列、純量、分隔符、索引與新增 map 欄位。
- [ ] regex selector、進階 Strategic Merge 指示、複合 replacement 及跨目錄元件。
- [x] 第四批 configMapGenerator、secretGenerator、名稱雜湊與引用更新。支援明列的 literals、envs、UTF-8 files，generatorOptions 的 labels、annotations、disableNameSuffixHash。
- [x] 多行資源、二進位檔案、個別 options、immutable、單一目標的 merge 和 replace，含覆蓋後的最終名稱引用。
- [ ] 二進位資料合併、遠端載入、Helm、外掛、edit 及進階轉換另驗。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- [core 範例](../../tests/fixtures/google/core-gke/SOURCE.md) 已用兩版上游產生相同 golden。`tests/google_cli.rs` 另測本機 overlay、重導向與 5,000 筆管線。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- [混合 patch 範例](../../tests/fixtures/google/patches/kustomization.yaml) 已比對兩個入口。只接受明確選取單一物件的目標。任何一步無法套用都會在輸出之前回退。
- [元件與欄位替換範例](../../tests/fixtures/google/components/kustomization.yaml) 驗證先套用元件，再用轉換後的 Service 名稱、標籤及設定值更新欄位。`components_and_replacements_use_the_parent_and_reject_partial_results` 驗證循環與越界檔案、選取失敗、欄位型別及失敗不輸出。
- [Generator 範例](../../tests/fixtures/google/generators/kustomization.yaml) 只使用假資料。兩版上游的雜湊以空字串作名稱欄位，見 [5.8.3 的 hasher](https://github.com/kubernetes-sigs/kustomize/blob/kustomize/v5.8.3/api/hasher/hasher.go)。重用 Rush SHA-256，驗證正規排序、HTML 字元、中文字與名稱引用。
- `mixed_resource_order_and_fixture_limits` 驗證 18 種資源的排序及重複套用大型註解的限制。多層 overlay 共用 8 MiB 複製預算。
- [多行文件](../../tests/fixtures/google/literal-blocks/expected.yaml)、[二進位檔案](../../tests/fixtures/google/generator-binary/expected.yaml)、[merge](../../tests/fixtures/google/generator-merge/expected.yaml)、[replace](../../tests/fixtures/google/generator-replace/expected.yaml)、[options](../../tests/fixtures/google/generator-options/expected.yaml) 都使用合成資料。兩版上游在 C、en_US.UTF-8 的結果一致，`kustomize_literal_blocks_binary_and_overlay_generators_are_byte_exact` 使用空 PATH 逐位元組驗收。`generator_overlays_only_merge_a_single_supported_target` 另驗證檔案邊界、重複目標、名稱雜湊及不支援時不印出部分結果。
- [10 筆新量測](../benchmarks/google-cli-022-render.csv) 各 100 對和兩種語系，合計 1,020 對相符。另以 4 個 worker 每端各執行 200 次，輸出都相同。用戶端 CPU 的 P50 比值中位數，kustomize 為 3.92 倍，kubectl kustomize 為 14.29 倍。
- `9705daa` 的四路並行初測中，二進位 generator 每秒呼叫數為原版 255.1、Rush 185.0。[加長複測](../benchmarks/google-cli-022-release-render.csv) 將每端每種並行樣本增加到 200 次，原版 272.1、Rush 415.4。10 種渲染形式各 100 對計時與兩種語系驗收合計 1,020 對無差異。
