# 004 小工具第一組

- 狀態：未開始
- 優先級：P1
- 依賴：008（試行與追蹤要先就位）、010（工具在 shell process 內執行時的安全）

## 問題

以下小工具 rush 沒有在 process 內執行，每次呼叫都要啟動外部程式（約 1–2 ms，2026-12-12 的 BENCHMARKS.md 量測為 1.1–1.9 ms）。次數（2026-12-13，rush:console）：

| 工具 | 次數 |
|---|---:|
| `sleep` | 2664 |
| `cp` | 1402 |
| `date` | 864 |
| `base64` | 670 |
| `timeout` | 504 |
| `tee` | 147 |
| `shasum` | 289 |

這七個合計 6,540 次。

## 範圍

每個工具只接手一組被證明的形式：

- `sleep N`（整數與小數，依 `/bin/sleep` 的行為）。`sleep` 的行為是等待，所以接手時只做等待與 `EINTR` 處理，不改變結束狀態。
- `cp` 的簡單形式：`cp 檔案 檔案`、`cp 檔案 目錄`，無選項，或 `-p` 之類的選項再逐一加入。
- `date` 的無參數形式與 `+FORMAT` 的常見格式，依 `TZ` 與 locale 的規則（`TZ` 已在 `ENV_NAMES` 中，遇到就交給外部程式）。
- `base64`：`base64`、`base64 -d` 的 stdin 形式與檔案形式。
- `timeout`：只在簡單的 `timeout N 命令` 形式接手；需要 process group 與 signal 的行為先交給外部程式（見 010）。
- `tee`：無選項與 `-a`，stdin 與多個檔案。
- `shasum`：`-a 1`、`-a 256` 與預設形式；輸出格式與 `/usr/bin/shasum` 相同。

## 不在範圍

- 其他選項與形式，一律交給外部程式。
- `timeout` 的 process group、信號傳遞。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] `tests/tools.rs` 新增的每個形式，C 與 en_US.UTF-8 各與系統程式比對 stdout、stderr、結束狀態，全部相同。
- [ ] 錯誤情況（檔案不存在、目錄不可寫、無效參數）的 stderr 與結束狀態與系統程式相同。
- [ ] `RUSH_TOOL_STRICT=1` 下，接手的形式不印出 `not an in-process form`；不接手的形式照舊交給外部程式。
- [ ] `RUSH_EXTERNAL=1` 時行為與接手前相同。
- [ ] 量測：每個工具的 CPU 時間，`rush -c` 與 `RUSH_EXTERNAL=1` 的差值寫入 BENCHMARKS.md。
- [ ] 在 008 的試行中，這些工具的 trace 與結果沒有差異。

## 風險

- `date` 與 `shasum` 的輸出依 locale 與 `TZ`，需要測試多種環境。
- `cp` 與 `tee` 會寫檔案。guard 的範圍要確認（見路線圖第 4 節第 5 點）；寫入的路徑若無法在路由時判斷，要交給執行時的 guard 檢查。
- `timeout` 若做錯，會留下子程序。
