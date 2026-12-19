# 022 Google 生態系原生支援

**版本 1.0 · 2026-12-16 · P0**　[主路線圖階段 9](../roadmap.md#5-階段與順序) · [索引](README.md)

## 決策與狀態

**2026-12-17**　使用者決定 `gws` 要完整原生支援（含登入與寫入），不需安裝原版。設計、階段與待決定事項見 [024](024-gws-native.md)（GitHub [#37](https://github.com/chrischeng-c4/rush/issues/37)）。下文的「沿用原指令、設定及登入方式」仍適用。「交回原版」描述目前行為，`gws` 的目標以 024 為準。

五個 P0 是 `gws`、`gcloud`、`gsutil`、`kubectl`、`kustomize`。首批各支援常用唯讀操作或本機渲染。長期目標是覆蓋 agent 實際使用的全部形式。沿用原指令、設定及登入方式。依正確性、節省 CPU、使用覆蓋率的順序驗收。

M0 已於 `3cfad15` 先行提交。五個 CLI 的首批路徑已在隔離的本機 API 和 fixture 上驗收，程式基準為 [017](017-gcloud.md)。本表列出各批目標，勾選狀態與證據以子議題為準。實作時同步更新本頁、子議題與量測，未證明相容的形式交回原版 CLI。

| 議題 | 優先級 | 範圍 | 進度 | 依賴 |
|---|---|---|---|---|
| [022a](022a-routing.md) | P0 | 指令分類、路由與基準量測 | 路由與啟動基準已驗證 | 001、017 |
| [022b](022b-google-api.md) | P0 | Google API、驗證與 HTTP 共用基礎 | 共用讀取已實作 | 012、017、022a |
| [022c](022c-gcloud.md) | P0 | gcloud 擴充 | 前三批、表格、YAML、投影與跨頁多欄排序和篩選 | 022b |
| [022d](022d-storage.md) | P0 | Cloud Storage 與 gsutil | 目錄、萬用字元、容量、MD5 與分段 cat | 022b |
| [022e](022e-workspace.md) | P0 | Google Workspace CLI | 16 服務、39 個 GET、schema、Sheets +read、分頁與四種格式 | 022b |
| [022f](022f-kubectl.md) | P0 | Kubernetes 設定與 API | 22 種資源、表格、logs、JSONPath、探索、top、describe 與單次 wait 子集 | 022a、022b |
| [022g](022g-kustomize.md) | P0 | YAML 子集與 Kustomize 渲染 | 本機 overlay、patch、component、replacement、多行 YAML 與 generator 子集 | 022a |
| [022h](022h-credentials.md) | P0 | 既有登入、GKE 外掛與憑證相容 | 取證與 GKE 部分完成 | 022b、022e、022f |
| [022i](022i-streaming.md) | P0 後續 | 串流、大型資料與進階格式 | 分頁、取消與大型管線已驗證 | 022c–022g |
| [022j](022j-writes.md) | P0 後續 | 寫入、部署與 guard | 保留外部執行 | 022h、022i |
| [022k](022k-verification.md) | P0 | 相容性驗證、效能及推出 | 本機驗收 473 種形式及 311 組 API 情境，尚未試行 | 貫穿各階段 |
| [022l](022l-ecosystem.md) | P1–P3 | 其他 Google 生態 CLI | 未驗收 | 首批 P0 驗收 |

## 里程碑

| 順序 | 工作 | 出口 |
|---|---|---|
| M0 | 持久化決策 | 主文件、索引、022a–l 與驗收清單齊全 |
| M1 | 路由及基準 | 五個名稱與形式分類、實際路由及外部基準可核對 |
| M2 | 共用能力 | HTTP、驗證、分頁、JSON、YAML 與測試工具可重用 |
| M3 | 五條 P0 工作線 | 下表五個首批及組合通過相容性驗收 |
| M4 | 既有登入與日常組合 | GKE、Workspace、管線、命令替換與重導向通過 |
| M5 | 進階唯讀與串流 | 第二至第四批讀取、格式、取消與完整性通過 |
| M6 | 寫入與部署 | 每項通過 guard、一次性環境、授權及副作用驗證 |
| M7 | 擴大生態系 | 首批 P0 驗收後，依頻率與 CPU 收益排 022l |

### 本輪可驗證的範圍

**`cc7886a` 同版驗收**　473 種指令形式另加 311 組 API 情境，在 C 和 en_US.UTF-8 共完成 1,568 次原版對照與 15,680 次 shell 路徑檢查，沒有差異或跳過。macOS 396 項通過，2 項既有忽略，行覆蓋率 95.18%。[同版量測](../../BENCHMARKS.md#五個-cli-同版複測) 和 [460 筆 CSV](../benchmarks/google-cli-022-release.csv) 涵蓋各批成功形式，使用本機模擬服務和假帳戶。下列早期批次保留各自的版本和樣本數。

- M0–M2 已建立文件、路由、量測與共用 Rust 模組。M3 五個工具已涵蓋下方首批組合。release `b0de79e` 比對 317 種形式，含 10 種預期失敗。6,774 對輸出與狀態均一致。另跑 6,340 次 shell 路徑檢查，包含命令替換、管線與同名覆蓋。[量測說明](../../BENCHMARKS.md#google-cli-022)與 [CSV](../benchmarks/google-cli-022.csv) 記錄各項成本。對照版本、限制與未完成項目分別列在 022a–k。
- M4 已驗證常用 shell 組合、明確 token、受限 GKE 外掛與 SDK 取證。Workspace 加密登入保留原版。M5 部分涵蓋 Storage 目錄、萬用字元、MD5 與分段下載，Workspace 分頁、schema、Sheets +read 和格式，Kubernetes YAML、表格、Pod 日誌、JSONPath、API 探索、指標、部分 describe 及零逾時 wait，以及本機 overlay、patch、component、replacement 和 generator。
- 追加的 [45 種 Kubernetes 形式](../../scripts/google_cli_kube.py) 使總數達 362 種。`36a8d01` 的 724 次直接對照和 7,240 次 shell 路徑檢查全部相符。[新一批量測](../benchmarks/google-cli-022-kubernetes.csv) 另比對 930 對，前後兩版本量測合計 7,704 對。
- 再加入 [5 組 Kustomize 渲染 fixture](022g-kustomize.md) 的兩種入口，總計 372 種形式。744 次直接對照、7,440 次 shell 路徑檢查及 [1,020 對新增量測](../benchmarks/google-cli-022-render.csv) 均無差異。
- 加入 [45 組多筆 Cloud SDK 清單](022c-gcloud.md) 後累計 417 種形式。新一批的 90 次原版對照也比較 HTTP 順序和分頁參數，900 次 shell 路由檢查及 [990 對量測](../benchmarks/google-cli-022-cloud-rows.csv) 均相符。
- 加入 [56 組進階 JSONPath](022f-kubectl.md#jsonpath-支援範圍) 後，五個 CLI 共 473 種形式。`f1d8364` 的 946 次直接比對與 9,460 次 shell 路徑檢查皆相符。另有 [307 組 API 錯誤與空清單](022k-verification.md#api-錯誤與空清單) 的 614 次直接對照和 6,140 次路由驗證全部通過，包括 33 組後頁失敗。另有 [4 組慢速 429 情境](022k-verification.md#429-限流) 的 8 次對照和 80 次路由檢查。
- M6 未接手寫入命令。M7 尚未啟用其他工具。沒有移除任何外部回退，也還沒有 14 天實際使用統計。

## 功能矩陣

| 工具 | 首批 | 第二批 | 第三批 | 第四批與後續 |
|---|---|---|---|---|
| gcloud | 保留 config、取證、GKE 與 buckets JSON 子集。擴充 projects、run services 的 list/describe，container clusters describe、storage ls | compute instances、logging、builds、artifacts、IAM 讀取 | SQL、Pub/Sub、Functions、Secrets 中繼資料、DNS、Scheduler、AI、Services | filter、format、flatten、sort、limit、project 組合與部署 |
| gsutil / gcloud storage | ls、stat、objects describe | ls -l/-r、du、hash、前綴與萬用字元 | cat、Range、串流下載 | cp、mv、rsync、-m、rm、ACL、IAM、生命週期與版本 |
| gws | Drive files list/get、Sheets spreadsheets get/values get、Gmail users messages list/get、Calendar events list | Docs、Slides、Chat、Tasks、People、Drive permissions | Forms、Meet、Keep、Classroom、Admin Reports、Script、Events、Model Armor | schema、page-all、NDJSON、CSV、YAML、table、helper、workflow，之後傳輸與寫入 |
| kubectl | config current-context/get-contexts、get pods/deployments/services/namespaces -o json | 別名、-n、-A、-l、context、name/yaml/wide、GKE | describe、logs、top、api-resources、cluster-info、JSONPath | watch、logs -f、wait、rollout status、diff，之後 apply、patch、scale、delete、exec、port-forward |
| kustomize build / kubectl kustomize | resources、多文件 YAML、namespace、images、core GKE | 多層 base/overlay、namePrefix/nameSuffix、labels、annotations、replicas | JSON 6902、Strategic Merge、replacements、components | generators、hash、引用、遠端、Helm、外掛、edit、轉換 |

## 基準與移植來源

2026-12-16 本機版本為 gcloud 594.0.1、gsutil 5.38、gws 0.22.5、kubectl v1.36.6-dispatcher（內含 Kustomize 5.8.1）、kustomize 5.8.3。gcloud 的 133 個頂層群組、gws 的 18 個服務入口分別歸於各自的 CLI。BigQuery `bq` 2.1.42 已移至 [022l](022l-ecosystem.md) 的 P1。

Rush shell 在展開後檢查 PATH、guard 與形式。設定、JSON/YAML、本機渲染留在行程內。macOS 網路查詢交給[既有 daemon](../daemon.md)，共用 libcurl HTTP/2、IPC、分頁和記憶體快取。Linux 保留本機形式與網路回退。維持唯一 Rust 相依 `libc`。首批採呼叫端 token 及既有 gcloud 取證，GKE 已支援限定的 SDK 外掛，Workspace 加密登入與其他未驗證來源走原程式。

以 [faberline/core 39a463a](https://github.com/faberline/core/tree/39a463a4c9f55e551a230e0f306d87d093481c50/) 為移植參考。保留 MIT 授權與出處。

- [storage-object](https://github.com/faberline/core/tree/39a463a4c9f55e551a230e0f306d87d093481c50/crates/storage-object/src/gcs.rs) 的物件、generation、分頁與 HTTP 錯誤邏輯移植到現有傳輸。物件名稱、排序與憑證優先序依原 CLI 處理。
- [service-k8s](https://github.com/faberline/core/tree/39a463a4c9f55e551a230e0f306d87d093481c50/crates/service-k8s) 及 [service-auth](https://github.com/faberline/core/tree/39a463a4c9f55e551a230e0f306d87d093481c50/crates/service-auth) 提供資源、Workload Identity、憑證生命週期及快取失效參考。服務端驗證和本機登入分開。
- [cli-std](https://github.com/faberline/core/tree/39a463a4c9f55e551a230e0f306d87d093481c50/crates/cli-std/src/infrastructure/connect.rs) 與 [e2e-support](https://github.com/faberline/core/tree/39a463a4c9f55e551a230e0f306d87d093481c50/crates/e2e-support/src/infrastructure/kube.rs) 啟動外部 kubectl，取其參數與測試案例。採用 [GKE overlay](https://github.com/faberline/core/tree/39a463a4c9f55e551a230e0f306d87d093481c50/k8s/overlays/gke-test) 比對本機渲染。

## 首批組合

在隔離環境以假帳戶與本機 API 比對這些形式。

```sh
gcloud config get-value project
echo "$(gcloud config get-value project)"
gcloud container clusters list --format=json | jq '.[].name'
gcloud run services list --format=json
gsutil ls gs://example-bucket/
gsutil stat gs://example-bucket/example.txt
gws drive files list --params '{"pageSize":10}'
gws sheets spreadsheets values get --params '{"spreadsheetId":"ID","range":"A1:B5"}'
kubectl config current-context
kubectl get pods -n default -o json | jq '.items[].metadata.name'
kustomize build overlays/dev
kubectl kustomize overlays/dev
```

## 共同驗收

[022k](022k-verification.md) 記錄每批驗收。每次同步更新支援與回退清單、上游版本、測試命令和結果、效能數據、已知限制與下一步。

- 兩種 locale 比對 stdout、stderr、exit code 及副作用。直接、prefix、shim、管線、命令替換與重導向都要覆蓋。
- 用假 API 驗證認證、錯誤與大型輸出。區別行程內、daemon、外部取證與外部回退。遙測僅存匿名形式，不存識別碼、內容或憑證。
- 記錄 CPU、wall P50/P95、RSS、大小、啟動次數、冷熱與吞吐量。通過 fmt、Clippy、macOS 測試、95% 行覆蓋及 Linux 建置。
- 未驗證形式先回退。寫入結果不明不重放。依路線圖規則，回退需 14 天未使用及使用者同意才可移除。
