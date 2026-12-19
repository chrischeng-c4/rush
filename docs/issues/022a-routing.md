# 022a 指令分類、路由與基準量測

[022 總表](022-google-cli.md) · P0 · 依賴 001、017

## 範圍與設計

五個 CLI、agent prefix、zsh shim、直接執行與命令替換。

共用無 I/O 的形式判斷。靜態候選與實際路由分開統計，參數值、資源名和任意旗標不進入統計。

## 進度與限制

以同一套 Rust 解析器判定形式。靜態分類代表候選，最終仍須檢查 PATH、TTY、設定、登入和 daemon。

## 驗收

- [x] 五個名稱、子命令與已驗證旗標列入匿名形式，動態值保守分類。
- [x] 修正 gcloud config get、auth print-access-token、describe 與 list 的分類。
- [x] 一般命令、$(...)、管線和重導向共用路由。command、互動模式、PATH wrapper、函式、alias 及 RUSH_EXTERNAL=1 保留原語意。
- [x] 空 PATH、替身程式計數、RUSH_TOOL_STRICT 與 telemetry 驗明實際路由。記錄新舊 release 基準。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- `tests/form_coverage.rs` 和 `tests/google_cli.rs` 涵蓋匿名旗標、值、同名 wrapper、帶有 alias 和 function 的 zsh 快照、agent prefix、zsh shim、`$(...)`、重導向與管線。空 PATH 並設 `RUSH_EXTERNAL=1` 時，直接及命令替換均為外部找不到指令的 127。
- `b0de79e` 和 `ff4e3f8` 各 200 次交錯 release 啟動。`rush -c true` 的 CPU P50 為 2.17 和 2.16 ms，RSS 為 2.88 和 2.89 MiB。兩個版本的檔案分別為 3,203,968 和 2,723,744 bytes。新版本的輔助程式冷快取為 200 次啟動，熱快取為 0 次，強制執行外部替身 200 次。
- 另以本機已安裝的 Homebrew 和 Cloud SDK 路徑測試。隔離 HOME、kubeconfig、Discovery 快取和 daemon，兩種語系各使用裸命令及絕對路徑，比對 `gcloud config get-value project`、`gsutil hash -m hash-test.bin`、`gws schema drive.files.list`、`kubectl config current-context` 和 `kustomize build` 加 core-gke 目錄。共 20 次輸出和狀態相符。獨立 daemon 的 `rush stats --json` 顯示 `rush_inproc_calls=20`、`rush_daemon_calls=0`、`rush_ext_calls=0`，三種 shell 回退均為 0。未對既有帳戶或設定檔操作。
- `cc7886a` 完整量測前以各 200 次交錯執行核對 `rush -c true`。原始版 CPU P50 為 2.08 ms，這版為 2.10 ms。wall P50 由 7.10 ms 到 7.07 ms，RSS 由 2.89 MiB 到 2.91 MiB。執行檔由 2,723,744 增至 3,402,432 bytes。冷取證 200 次、命中快取 0 次、明確外部執行 200 次。
- 完整量測後再做相同的 200 次啟動測試。原始版和新版的 `true` 用戶端 CPU P50 為 2.05 / 2.07 ms，wall P50 為 6.96 / 6.89 ms。取證輔助程序和外部執行次數與前一輪相同。見 [兩輪啟動數據](../../BENCHMARKS.md#同版啟動與程序次數)。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 下一步依實際匿名統計辨識常用回退。
