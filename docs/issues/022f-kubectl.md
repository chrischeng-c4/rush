# 022f Kubernetes 設定與 API

[022 總表](022-google-cli.md) · P0 · 依賴 022a、022b

## 範圍與設計

kubectl v1.36.6-dispatcher、GKE 與一般 Kubernetes。

本機讀取 kubeconfig，選擇 context、cluster、user、namespace。以受限的資源映射與 API discovery 驗證 group/version、分頁、TLS 和驗證來源。未知外掛與敏感資源保留原程式。

## 進度與限制

core cli-std、e2e-support 的查詢會啟動外部 kubectl，只移植形式與測試。

## 驗收

- [ ] 第一批 config current-context/get-contexts、get pods/deployments/services/namespaces -o json。涵蓋 -n default 管線。
- [ ] 第二批常見別名、-n、-A、-l、--context、-o name/yaml/wide、GKE 登入與多檔合併。
- [ ] 第三批 describe、logs、top、api-resources、cluster-info、JSONPath。第四批 watch、logs -f、wait、rollout status、diff。
- [ ] apply、patch、scale、delete、exec、port-forward 交 022j，各自驗證副作用和生命週期。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- 相容性證據待補，效能尚未量測。紀錄格式見 [共同驗收](022-google-cli.md#共同驗收)。
- 下一步先用單檔 JSON/YAML 與隔離叢集測試。
