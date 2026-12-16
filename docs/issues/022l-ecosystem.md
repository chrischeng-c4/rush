# 022l 其他 Google 生態 CLI

[022 總表](022-google-cli.md) · P1–P3 · 依賴 首批 P0 驗收

## 範圍與設計

P1–P3 候選，以實際使用與 CPU 收益決定後續順序。

長駐代理、編譯器、建置與互動工具先保留外部執行。評估 shell 整合、訊號及生命週期，避免把服務數當 CLI 覆蓋率。

## 進度與限制

bq 已安裝，版本 2.1.42。其他候選版本與使用量待量測。

## 驗收

- [ ] P1 資料及應用工具涵蓋 bq、firebase、flutterfire、clasp、cbt、spanner-cli、dataform。bq query 可能計費或寫入，另審。
- [ ] P1 Kubernetes 與映像涵蓋 skaffold、kpt、crane、gcrane。
- [ ] P2 容器、驗證與代理涵蓋 helm、minikube、docker-credential-gcloud、docker-credential-gcr、git-credential-gcloud.sh、cloud-sql-proxy、alloydb-auth-proxy。
- [ ] P2 AI 與 Workspace 社群工具涵蓋 gemini、agy、adk、genkit、gam、gcalcli。
- [ ] P3 行動裝置、Web 與建置涵蓋 adb、fastboot、sdkmanager、avdmanager、apkanalyzer、flutter、dart、lighthouse、bazel、protoc。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- 相容性證據待補，效能尚未量測。紀錄格式見 [共同驗收](022-google-cli.md#共同驗收)。
- 下一步於五個 P0 首批驗收後建立各工具形式分布。
