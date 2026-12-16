# 022k 相容性驗證、效能及推出

[022 總表](022-google-cli.md) · P0 · 依賴 貫穿各階段

## 範圍與設計

五個 CLI 共用的測試、量測與推出程序。

先隔離設定和本機 mock，再做原版 CLI 的雙 locale 差分測試。實際網路與寫入不得為 shadow comparison 重跑。

## 進度與限制

差分腳本分開執行原版與 Rush，僅使用本機假資料。常駐 daemon CPU 必須和單次 CLI 啟動成本分開解讀。release 本機建置在 macOS arm64 測試，Linux 只交叉建置。

### 重現步驟

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo llvm-cov --locked --no-fail-fast --fail-under-lines 95
cargo build --release --locked
python3 -B scripts/google-cli-parity.py --require-all --routes
python3 -B scripts/google-cli-parity.py --suite errors --require-all --routes
python3 -B scripts/google-cli-parity.py --require-all --samples 20 --parallel 4 --csv target/google-cli.csv
```

預設 `--suite all` 涵蓋全部命令。`--suite baseline` 可重跑初始的 317 種，`--suite kubernetes` 只驗證後續新增的 Kubernetes 命令，`--suite render` 涵蓋額外五組 Kustomize 資料和兩個入口。`--suite jsonpath` 覆蓋進階 Kubernetes JSONPath。`--suite cloud` 比對多筆 Cloud SDK 清單的請求參數和輸出。兩種語系均檢查端點路徑、filter、pageSize、maxResults、pageToken 與 includeAllScopes 的順序和內容。僅在記憶體比對合成的查詢，不保留 HTTP 認證資料。CSV 路徑必須尚未存在。可用 `--filter 'kubectl logs'` 只跑單一命令群組。若已備好 [16 份指定修訂的公開 Discovery 文件](../../tests/fixtures/google/workspace/SOURCE.md)，可用 `--schema-cache` 另測 166 組離線 schema。使用 `--startup-before` 指向同樣設定建置的基準版 Rush，搭配 `--samples 200` 量測一般啟動、設定讀取和輔助程序次數。

`--routes` 會在 C 和 en_US.UTF-8 下檢查 agent prefix、zsh shim、pipefail、重導向、命令替換及暫時環境變數。命令替換去掉結尾換行，二進位 `gsutil cat` 先用 Base64 保留 NUL。另用合成的 PATH wrapper、`RUSH_EXTERNAL=1`、function、alias 確認四種優先順序。每一種都檢查 stdout、stderr 與退出碼。

## API 錯誤與空清單

[額外情境](../../scripts/google_cli_errors.py) 用 `--suite errors` 單獨執行，不計入 473 種指令形式或效能樣本。合成的測試帳戶、CA、OAuth 更新端點及 API 都在隔離環境內。gsutil 的匿名和已登入 403 診斷不同，錯誤測試只給原版暫存的 Boto 設定，使用本機 OAuth 取得假 token。Rush 使用同一個測試 token。

- 307 組包含 gcloud 200、gsutil 20、gws 17、kubectl 70。依設定的主要 HTTP 回應區分為 26 組 401、154 組 403、106 組 404、6 組 429 和 15 組正常回應下的邊界情況。包含 33 組後頁失敗。273 組預期退出 1，34 組預期退出 0，包括 Compute 僅發出警告的情況。
- 兩種語系共 614 次直接對照、6,140 次 shell 檢查，0 差異、0 跳過。逐次核對 stdout、stderr、退出碼、HTTP 方法、路徑、頁面游標與驗證標頭是否正確。HTTP 查詢內容和憑證不寫入報告。
- 不計 OAuth、discovery 及 shell 路由，直接比對中原版共 794 次資料請求，Rush 共 748 次。每個語系有 16 組 gcloud 401 由兩次改為一次，3 組 gsutil 401 由三次改為一次。另有一組未加 `--v2` 的 Functions describe 遇 404，原版兩次，Rush 一次。測試逐項檢查差額，不會為了比對次數重送失效 token。
- [八組 Rust 測試](../../tests/google/errors.rs) 覆蓋權限、服務提示、錯誤內容遮蔽、空清單、後頁錯誤保留前頁、表格、受損回應和不重放。這批完成後 macOS 串行測試 394 項通過、0 失敗、2 項既有忽略，行覆蓋率 95.19%（60,502 / 63,562）。

## 驗收

- [x] 比對 stdout、stderr、結束狀態、執行次數及副作用，C 和 en_US.UTF-8 各一次。
- [x] 覆蓋直接、agent prefix、zsh shim、pipeline、命令替換、重導向、pipefail、訊號、下游提早結束。
- [x] 覆蓋 PATH、wrapper、alias、function、暫時指派、RUSH_EXTERNAL、daemon 不可用與回退。
- [x] 覆蓋 URL、標頭、分頁、401、403、429、逾時、token 與內容不入紀錄。
- [x] 量測 CPU、wall、P50/P95、RSS、大小、外部程序數、冷熱快取與並行吞吐量。更新 BENCHMARKS.md。
- [x] 通過 fmt、Clippy、macOS 測試、95% 行覆蓋及 Linux 建置。未跑或跳過的項目需明列。
- [ ] 依 008 試行。回退移除需 14 天未使用且經使用者同意。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- `cargo test --test google_cli --test gcloud_parity --test form_coverage`、`python3 scripts/google-cli-parity.py`。未修改的 4e6549d 在本機 95% 門檻下量得 94.78%。
- 首批檢查點使用 `cargo llvm-cov --locked --no-fail-fast --fail-under-lines 95`。302 項通過，0 失敗，2 項原有的 `#[ignore]` 壓力測試未納入（search_matrix、many_random_commands），行覆蓋率 95.01%。加入 Workspace 和 Cloud 資源與格式後重跑為 314 項通過，0 失敗，95.04%。加入 Kubernetes 表格、patch 與 generator 後通過 332 項，0 失敗，95.09%。加入分段下載、Workspace 格式與設定檔防護後通過 343 項，0 失敗，95.09%。
- `45bfffd` 集合 317 種形式。macOS 完整測試 358 項通過、0 失敗、2 項既有 ignore，60,836 行中覆蓋 57,871 行（95.13%）。加入 GKE 中斷測試後有一輪暫存 Git repo 的監控程序卡住。停止該測試程序後出現 IPC 錯誤。改用 `TMPDIR=/private/tmp` 原樣重跑，該項與全套皆通過，359 項成功、0 失敗、2 項忽略，行覆蓋 95.14%。fmt、Clippy 及 `x86_64-unknown-linux-musl` 全目標交叉建置成功。musl 建置仍有既有的 `libc` 時間型別棄用與 `MetadataExt` 未使用警告，Linux 未執行測試。
- [逐項數據](../benchmarks/google-cli-022.csv) 共 307 列。成功案例各做 22 對比對，另有 10 種預期錯誤各做 2 對，總計 6,774 對完全相符。另有四路並行結果亦逐次核對。版本、樣本和兩輪一般啟動量測見 [BENCHMARKS.md](../../BENCHMARKS.md#google-cli-022)。
- [路由檢查](../../scripts/google_cli_routes.py) 另外執行 634 次直接原版對照及 6,340 次 shell 路徑檢查，0 差異、0 跳過。完整 16 份 Discovery 的 schema 對照為 166 組全部相符。
- 加入 45 種 Kubernetes 監測與查詢形式後，release 全套 362 種形式在兩種 locale 共 724 組原版對照、7,240 次 shell 檢查，無差異或跳過。macOS 完整測試 371 項成功、0 失敗、2 項忽略，行覆蓋率 95.19%（59,028 / 62,013）。其中暫存 Git 監控再次停滯，停止該測試的 fsmonitor 後 Git 自行重啟，該案例通過。Clippy、fmt 與 musl 全目標建置成功。
- 原樣複測時 Git 正常完成，已有的 guard 單元測試在 `rm safe_file_xyz` 的靜態判斷失敗。單獨重跑通過，另以 `RUST_TEST_THREADS=1 TMPDIR=/private/tmp` 跑完整的同一檢查，無干預下 371 項成功、0 失敗、2 項忽略，覆蓋率 95.13%（58,996 / 62,013）。保留 guard 與所有原測試。
- `a009cf1` 的 [Kubernetes 量測](../benchmarks/google-cli-022-kubernetes.csv) 有 42 種成功形式各 22 對，加上 3 種預期錯誤各 2 對，930 對全部相符。兩批計時與雙語系對照共 7,704 對，分別保留量測版本。
- 多行 YAML 和 generator 測試加入後，372 種形式的 744 次直接對照、7,440 次 shell 路由以及 [1,020 對新增量測](../benchmarks/google-cli-022-render.csv) 均無差異。前三批合計 8,724 對量測。macOS 串行測試 377 項通過、0 失敗、2 項原有忽略，行覆蓋率 95.16%（59,404 / 62,424）。fmt、Clippy、musl 全目標建置成功。
- 多筆清單再增加 45 種形式。雙語系 90 次直接對照和 900 次 shell 檢查均相符，另完成 [990 對量測](../benchmarks/google-cli-022-cloud-rows.csv)。累計 417 種形式，四批分別取樣共 9,714 對。macOS 串行測試 382 項通過、0 失敗、2 項原有忽略，行覆蓋率 95.19%（59,762 / 62,785）。fmt、Clippy、musl 全目標建置成功。
- 加入進階 JSONPath 後，473 種形式，含 460 種成功與 13 種預期錯誤。單一 release 實測 946 次直接對照與 9,460 次 shell 路由全部相符，無跳過。16 份公開 Discovery 的 166 次對照也全部通過。新增 [1,232 對計時與語系驗證](../benchmarks/google-cli-022-jsonpath.csv)，五批個別版本共 10,946 對。macOS 串行測試 386 項通過、0 失敗、2 項原有忽略，行覆蓋率 95.20%（60,016 / 63,044）。fmt、Clippy、musl 全目標建置成功。
- [API 錯誤與空清單](#api-錯誤與空清單) 與指令矩陣內的 13 種預期錯誤分開追蹤。
- 下一步依 [008](008-trial-and-rollout.md) 的使用者試行決策追蹤實際覆蓋率。沒有啟用使用者環境或移除任何回退。
