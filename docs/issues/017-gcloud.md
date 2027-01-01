# 017 `gcloud`

本頁保留階段 7 的初始範圍和量測。階段 9 的現行指令、分頁、設定和認證行為見 [022c](022c-gcloud.md)、[022d](022d-storage.md)、[022h](022h-credentials.md)。完整原生支援的規格見 [038](038-gcloud-native.md)。

- 狀態：已完成（`src/gcloud.rs`、`src/daemon.rs`、`tests/gcloud_parity.rs`）
- 優先級：P1
- 依賴：D5（登入來源）、008（試行）、010（in-process 的安全）、D4（HTTPS，API 呼叫需要）

## 問題

`gcloud` 每次啟動的 CPU 約 357.1 ms（`gcloud --version`，中位數，2026-12-13），是 `gh` 的六倍以上、`git` 的四十倍以上。使用次數只有 411 次（14 天），但累計的上限約 150 s（粗估）。

使用的分布（2026-12-13）：

| 命令 | 占 `gcloud` 的比例 |
|---|---:|
| `auth print-access-token` | 29% |
| `config get-value` | 27% |
| `container node-pools` | 7% |
| `container clusters` | 6% |
| `storage buckets` | 6% |

`gcloud` 是用 Python 寫的程式。路線圖第 0 節把它列為要替換的對象（不屬於「script 語言」的不改寫範圍）。

## 範圍

依序，每個命令各自一個形式清單：

1. **`config get-value`**：讀取設定的值（project、account、region、zone 等）。gcloud 的設定依 `CLOUDSDK_CONFIG` 與 active configuration 決定；要依相同的順序（環境變數、`--configuration`、設定檔）讀取。
2. **`config list`**：列出目前設定。
3. **`auth print-access-token`**：依 D5 的決定。輸出就是 token；在 D5 決定前，維持回退。
4. **`container clusters`、`container node-pools`、`storage buckets`**：依使用量與 API 的行為，各自評估。這些需要 HTTPS 與登入，所以依 012 的基礎與 D4、D5。

其餘子命令依使用量決定，不在本議題的預設範圍內。

## 不在範圍

- `gcloud` 的寫入命令（建立、刪除、更新資源）。在使用者決定之前，全部維持回退。
- `gcloud` 的 `components`、`init` 等安裝與設定命令。

## 驗收條件

- [x] 不需要任何設定，且 agent 寫的命令不因此改變。
- [x] `config get-value`（含 `config get` 別名）：對測試用的設定目錄（`CLOUDSDK_CONFIG`）比對 stdout、stderr、結束狀態，與 `gcloud` 相同；C 與 en_US.UTF-8 各一次。
- [x] `config list`：同上（支援預設 INI、`--format=json`、`--format=value(...)`）。
- [x] 優先順序測試：旗標（`--project`/`--account`/`--billing-project`/`--quiet`）> `CLOUDSDK_<SECTION>_<PROP>` > `--configuration` > `CLOUDSDK_ACTIVE_CONFIG_NAME` > `active_config` > INI > `<sdk_root>/properties` 結果與 `gcloud` 相同。
- [x] `auth print-access-token`：經 `rush --daemon` RAM-only 15 分鐘快取（含帳戶/設定變更或 401 失效重試，絕不寫入 trace、stats 或 debug log，並於 `tests/gcloud_parity.rs` 以假 token 驗證）。
- [x] 其餘子命令（`container clusters list --format=json`、`container node-pools list --cluster <c> --format=json`、`storage buckets list --format=json`）：已以假伺服器比對分頁與格式；寫入與其餘子命令維持回退。
- [x] 量測：`gcloud` 與 rush 內 `config get-value` 的 wall / CPU 差值寫入 BENCHMARKS.md。

## 風險

- **設定的優先順序**：`CLOUDSDK_*` 環境變數、`--configuration`、`--project` 與 active configuration 的順序若錯，會讀到錯誤的 project。
- **設定檔格式**：gcloud 的設定檔格式由 gcloud 版本決定。要記錄測試用的版本；版本不符時交給 `gcloud`。
- **token**：`auth print-access-token` 的 stdout 是 token。這個輸出本來就是給 agent 的；但 rush 不得在 log、trace 或其他地方保存它（見路線圖規則 10 與 D5）。
- **API 的分頁與錯誤**：`container`、`storage` 的 API 分頁與錯誤訊息要與 `gcloud` 相同，否則 agent 會得到不完整的結果。
- **輸出格式**：`--format`（json、yaml、table）與預設格式的細節。
