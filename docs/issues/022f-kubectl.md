# 022f Kubernetes 設定與 API

[022 總表](022-google-cli.md) · P0 · 依賴 022a、022b

## 範圍與設計

kubectl v1.36.6-dispatcher、GKE 與一般 Kubernetes。

本機讀取 kubeconfig，選擇 context、cluster、user、namespace。以受限的資源映射與 API discovery 驗證 group/version、分頁、TLS 和驗證來源。未知外掛與敏感資源保留原程式。

## 進度與限制

支援 current-context、get-contexts 與22 種資源的單筆或清單，含一般表格、`-o wide/json/name/yaml`、JSONPath 子集、`-n`、`-A`、`-l`、`--context`、`--field-selector`、`--chunk-size` 及 JSON/YAML `--show-managed-fields`。支援多檔 KUBECONFIG、API discovery、continue、行內 CA、明確 token 及限定 SDK 外掛。檔案型用戶端憑證、未知外掛、TLS 略過驗證、自訂 `KUBERC` 和 `~/.kube/kuberc` 偏好設定等保留原版。

### 已驗證的資源映射

- `v1` namespace範圍有 pods (po)、services (svc)、configmaps (cm)、persistentvolumeclaims (pvc)、serviceaccounts (sa)、resourcequotas (quota)、limitranges (limits)、replicationcontrollers (rc)。
- `v1` 叢集範圍有 namespaces (ns)、nodes (no)、persistentvolumes (pv)。
- `apps/v1` namespace範圍有 deployments (deploy)、statefulsets (sts)、daemonsets (ds)、replicasets (rs)。
- `batch/v1` namespace範圍有 jobs、cronjobs (cj)。
- `networking.k8s.io/v1` namespace範圍有 ingresses (ing)、networkpolicies (netpol)。
- `policy/v1` namespace範圍有 poddisruptionbudgets (pdb)。
- `autoscaling/v2` namespace範圍有 horizontalpodautoscalers (hpa)。
- `storage.k8s.io/v1` 叢集範圍有 storageclasses (sc)。

## 驗收

- [x] 第一批 config current-context/get-contexts、get pods/deployments/services/namespaces -o json。涵蓋 -n default 管線。
- [x] 第二批常見別名、-n、-A、-l、--context、-o name/yaml、受限 GKE 登入與多檔合併。
- [x] 第二批一般及 wide 表格，使用 Kubernetes Table 的優先級與欄名，支援 `--no-headers`。未提供可辨識 Table、欄位含控制字元或非 ASCII、YAML 含浮點數及多行字串時回退。
- [x] 第三批 JSONPath 的欄位、索引、萬用陣列、單層 range 與 jsonpath-as-json 子集。
- [x] 第三批單一 Pod 的 `logs`，含 `-c`、`--previous`、`--tail`、`--limit-bytes`、整數 h/m/s 的 `--since`、`--timestamps`、`--prefix`。確認 Pod 的 namespace 和容器，尊重 default-container 註解。只處理可在 16 MiB RPC 內回傳的 UTF-8 日誌。
- [ ] 第三批 describe、top、api-resources、cluster-info、進階 JSONPath。第四批 watch、logs -f、wait、rollout status、diff。
- [ ] apply、patch、scale、delete、exec、port-forward 交 022j，各自驗證副作用和生命週期。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- `tests/google_cli.rs`、`tests/google/reads.rs` 與差分腳本驗證 context 排序、namespace、分頁、TLS 與 selector。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 60 種 kubectl 形式、120 組雙 locale 原版比對一致。包含本機 kustomize。`kubernetes_groups_scope_and_selectors_survive_pagination` 另驗證分頁後保留欄位篩選，拒絕 scope 或 kind 不符的資料。`kubernetes_logs_validate_container_and_namespace_before_reading_bytes` 檢查查詢字串，拒絕無效容器、錯誤 namespace、ephemeral container 和不支援的持續讀取。
