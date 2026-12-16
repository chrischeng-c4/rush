# 022f Kubernetes 設定與 API

[022 總表](022-google-cli.md) · P0 · 依賴 022a、022b

## 範圍與設計

kubectl v1.36.6-dispatcher、GKE 與一般 Kubernetes。

本機讀取 kubeconfig，選擇 context、cluster、user、namespace。以受限的資源映射與 API discovery 驗證 group/version、分頁、TLS 和驗證來源。未知外掛與敏感資源保留原程式。

## 進度與限制

支援 current-context、get-contexts 與 22 種資源的單筆或清單，含一般表格、`-o wide/json/name/yaml`、JSONPath 子集、`-n`、`-A`、`-l`、`--context`、`--field-selector`、`--chunk-size` 及 JSON/YAML `--show-managed-fields`。支援多檔 KUBECONFIG、API discovery、continue、行內 CA、明確 token 及限定 SDK 外掛。檔案型用戶端憑證、未知外掛、TLS 略過驗證、自訂 `KUBERC` 和 `~/.kube/kuberc` 偏好設定等保留原版。

### 已驗證的資源映射

- `v1` namespace 範圍有 pods (po)、services (svc)、configmaps (cm)、persistentvolumeclaims (pvc)、serviceaccounts (sa)、resourcequotas (quota)、limitranges (limits)、replicationcontrollers (rc)。
- `v1` 叢集範圍有 namespaces (ns)、nodes (no)、persistentvolumes (pv)。
- `apps/v1` namespace 範圍有 deployments (deploy)、statefulsets (sts)、daemonsets (ds)、replicasets (rs)。
- `batch/v1` namespace 範圍有 jobs、cronjobs (cj)。
- `networking.k8s.io/v1` namespace 範圍有 ingresses (ing)、networkpolicies (netpol)。
- `policy/v1` namespace 範圍有 poddisruptionbudgets (pdb)。
- `autoscaling/v2` namespace 範圍有 horizontalpodautoscalers (hpa)。
- `storage.k8s.io/v1` 叢集範圍有 storageclasses (sc)。

### 其他唯讀形式

| 命令 | 原生範圍 | 交給上游的情況 |
|---|---|---|
| `api-resources` | `-o name/wide`、`--no-headers`、`--sort-by=name/kind`、`--namespaced[=false]`、`--verbs`、`--categories`、`--api-group` | 非 v1 核心 API、不一致的 group/version、超出每群組 16 個或合計 128 個非核心版本 |
| `cluster-info` | 預設查 `kube-system`，可用 `-n` 指定。辨識單埠 Service 的 proxy URL、443 與名為 https 的 port | 多埠、外部負載平衡器、namespace 不符、還有下一頁或 `dump` |
| `top pods`、`top nodes` | `metrics.k8s.io/v1beta1` 單筆及清單，支援 CPU、記憶體排序、selector、隱藏標題。Pod 有 `-A`、`--containers`、`--sum`。Node 預設依 allocatable 計算，也能用 `--show-capacity` | 指標或節點缺失、未完整分頁、數量無法精確解析、數值溢位 |
| `describe` | 單一 Active Namespace，或單一 ConfigMap 的 data、binaryData 大小與 `--show-events=false` | namespace 有 quota 或 LimitRange、需要列出事件、特殊註解及其他資源 |
| `wait --timeout=0s` | 單筆 `--for=condition=Ready[=True]` 等條件、`--for=jsonpath={.status.phase}=Running` 等單欄比較，支援 `-o name/json` | 非零或預設逾時、複雜 JSONPath、等待建立或刪除、多筆資源 |

`api-resources` 依群組偏好的 API 版本選擇相同名稱的資源，略過子資源和未宣告動詞的項目。列舉 API 名稱不會開放新類型的資料查詢。一般資源讀取仍受上方 22 種映射限制。一次性的 `wait` 檢查 observedGeneration，未達條件時沿用原版的狀態 1 與 stderr。

### JSONPath 支援範圍

- `-o jsonpath` 支援點號欄位、以 `\.` 逸出的 label 與 annotation 鍵、正負整數索引、陣列萬用字元、半開區間與正步長切片。可以在自訂文字中用單、雙引號加入換行和 tab。
- 支援單層 `range`。篩選器可以檢查欄位存在、字串或布林相等與不等，以及整數的大小。欄位缺少時不符合條件，包括使用 `!=` 時。布林 false 仍算欄位存在。支援物件與陣列的緊湊 JSON，以及單一選取式的 `jsonpath-as-json`。
- 不執行任意表達式。模板最多 2,048 bytes、32 段、每條路徑 16 層、條件欄位 8 層，中間選取結果上限 100,000 筆。複合條件、遞迴搜尋、正規表示式、負步長、超界索引、複雜型別比較或超出限制時保留上游。所有頁面合併後才進行索引與切片。

```sh
kubectl get pods -o 'jsonpath={.items[?(@.status.phase=="Running")].metadata.name}'
kubectl get pods -o 'jsonpath={.items[-2:].metadata.name}'
kubectl get pods -o 'jsonpath={.items[*].metadata.labels.app\.kubernetes\.io/name}'
kubectl get pod/api-0 -o 'jsonpath={range .spec.containers[*]}{.name}{"\t"}{.image}{"\n"}{end}'
```

## 驗收

- [x] 第一批 config current-context/get-contexts、get pods/deployments/services/namespaces -o json。涵蓋 -n default 管線。
- [x] 第二批常見別名、-n、-A、-l、--context、-o name/yaml、受限 GKE 登入與多檔合併。
- [x] 第二批一般及 wide 表格，使用 Kubernetes Table 的優先級與欄名，支援 `--no-headers`。未提供可辨識 Table、欄位含控制字元或非 ASCII、YAML 含浮點數及多行字串時回退。
- [x] 第三批 JSONPath 的欄位、索引、萬用陣列、單層 range 與 jsonpath-as-json 子集。
- [x] 第三批單一 Pod 的 `logs`，含 `-c`、`--previous`、`--tail`、`--limit-bytes`、整數 h/m/s 的 `--since`、`--timestamps`、`--prefix`。確認 Pod 的 namespace 和容器，尊重 default-container 註解。只處理可在 16 MiB RPC 內回傳的 UTF-8 日誌。
- [x] 第三批 `describe`、`top`、`api-resources`、`cluster-info` 的上述子集。第四批零逾時 `wait`。
- [x] 進階 JSONPath 的條件、切片、物件、標籤鍵和單層 range 子集。
- [x] 401、403、404 及部分 429。查無單一物件時，非預設 namespace 另查一次存在性。單筆、清單、selector、logs、describe 與 cluster-info 的診斷分開處理。沒有 Metrics API 時回報原版的 `Metrics API not available`。
- [x] [續頁失敗測試](../../tests/google/errors.rs) 檢查空 List、已收到的 JSON、YAML、name、JSONPath、一般和 wide 表格，包括欄名及 `--no-headers`。未知的 Table 或損壞回應不會印出誤導性的部分成功。
- [ ] 更多資源的 describe、複合 JSONPath、watch、logs -f、持續 wait、rollout status、diff。上游 `rollout status --watch=false` 實測仍送出 watch 請求，維持原版執行。
- [ ] apply、patch、scale、delete、exec、port-forward 交 022j，各自驗證副作用和生命週期。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- `tests/google_cli.rs`、`tests/google/reads.rs` 與差分腳本驗證 context 排序、namespace、分頁、TLS 與 selector。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 60 種 kubectl 形式、120 組雙 locale 原版比對一致。包含本機 kustomize。`kubernetes_groups_scope_and_selectors_survive_pagination` 另驗證分頁後保留欄位篩選，拒絕 scope 或 kind 不符的資料。`kubernetes_logs_validate_container_and_namespace_before_reading_bytes` 檢查查詢字串，拒絕無效容器、錯誤 namespace、ephemeral container 和不支援的持續讀取。
- [整合測試](../../tests/google/inspect.rs) 驗證 discovery 版本選擇、整數 nanocores 先加總再進位、Node 指標與容量對應、Service 連結、ConfigMap 的 UTF-8 和二進位大小、過期 generation 與 RPC 輸入檢查。[差分案例](../../scripts/google_cli_kube.py) 列出新增的 42 種成功和 3 種條件未達成形式。合計 105 種 kubectl 形式，210 組直接比對與 2,100 次 shell 路由檢查一致。
- [新增的 42 筆量測](../benchmarks/google-cli-022-kubernetes.csv) 各 20 對，搭配雙語系及預期失敗，共 930 對相符。原版用戶端 CPU 及 wall time 的 P50 比值中位數為 14.30 倍和 2.88 倍。下一步驗證進階 JSONPath 和持續讀取。
- [022g](022g-kustomize.md) 增加 5 個 `kubectl kustomize` 渲染案例，kubectl 合計 110 種。
- [JSONPath 的 56 筆量測](../benchmarks/google-cli-022-jsonpath.csv) 各有 20 對計時和雙語系比對，1,232 對全部相符。另有 1,120 次 shell 路由比對一致。kubectl 合計 166 種形式。
