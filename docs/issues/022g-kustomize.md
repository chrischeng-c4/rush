# 022g YAML 子集與 Kustomize 渲染

[022 總表](022-google-cli.md) · P0 · 依賴 022a

## 範圍與設計

kustomize 5.8.3 及 kubectl kustomize 5.8.1 共用渲染引擎。

以受限的 YAML 型別和記錄順序解析本機檔案。完整檢查後才輸出。拒絕未驗證 YAML、路徑逸出、外掛與遠端來源。

## 進度與限制

目前只有 glab 的特定設定解析。兩個上游版本須分開比對。

## 驗收

- [ ] 第一批 resources、多文件 YAML、namespace、images，core 的 StatefulSet 與 Service 範例。
- [ ] 第二批多層 base/overlay、namePrefix、nameSuffix、labels、annotations、replicas。
- [ ] 第三批 JSON 6902、Strategic Merge Patch、replacements、components。
- [ ] 第四批 configMapGenerator、secretGenerator、名稱雜湊與引用更新。遠端載入、Helm、外掛、edit 及進階轉換另驗。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- 相容性證據待補，效能尚未量測。紀錄格式見 [共同驗收](022-google-cli.md#共同驗收)。
- 下一步先匯入 core GKE overlay，比對多文件輸出、排序、縮排與引號。
