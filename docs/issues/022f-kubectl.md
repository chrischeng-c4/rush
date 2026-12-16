# 022f Kubernetes 設定與 API

[022 總表](022-google-cli.md) · P0 · 依賴 022a、022b

## 範圍與設計

kubectl v1.36.6-dispatcher、GKE 與一般 Kubernetes。

本機讀取 kubeconfig，選擇 context、cluster、user、namespace。以受限的資源映射與 API discovery 驗證 group/version、分頁、TLS 和驗證來源。未知外掛與敏感資源保留原程式。

## 進度與限制

支援 current-context、get-contexts 與四種資源的單筆或清單，含 `-o json/name/yaml`、`-n`、`-A`、`-l` 與 `--context`。支援多檔 KUBECONFIG、API discovery、continue、行內 CA、明確 token 及限定 SDK 外掛。檔案型用戶端憑證、未知外掛、TLS 略過驗證等保留原版。

## 驗收

- [x] 第一批 config current-context/get-contexts、get pods/deployments/services/namespaces -o json。涵蓋 -n default 管線。
- [x] 第二批常見別名、-n、-A、-l、--context、-o name/yaml、受限 GKE 登入與多檔合併。
- [ ] 第二批 -o wide 和更多 GKE 設定。YAML 的浮點數與多行字串尚未驗證。
- [ ] 第三批 describe、logs、top、api-resources、cluster-info、JSONPath。第四批 watch、logs -f、wait、rollout status、diff。
- [ ] apply、patch、scale、delete、exec、port-forward 交 022j，各自驗證副作用和生命週期。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- `tests/google_cli.rs`、`tests/google/reads.rs` 與差分腳本驗證 context 排序、namespace、分頁、TLS 與 selector。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 下一步擴充表格與 JSONPath。
