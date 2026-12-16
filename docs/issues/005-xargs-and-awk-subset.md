# 005 `xargs` 與 `awk` 子集

- 狀態：已完成（`src/awk_xargs.rs` + pipeline fusion + `guard::deny_argv`，`tests/awk_xargs_parity.rs`）
- 優先級：P1
- 依賴：004（同一批的工具）、008、010

## 2026-12-16 的更新

[021](021-agent-pipelines.md) 加入 `find data -name '*.json' -print0 | xargs -0 jq -r '.name'`。小批次以 NUL 分隔，空白、換行、反斜線與引號均保留。大批次、非 UTF-8 與指定分批方式交給原生 xargs。工具超出內建範圍不必重啟 shell。[023](023-partial-pipeline-fusion.md) 讓唯讀子命令的 xargs 也可以在合併區段中間。每批組好參數後仍要檢查 guard，子命令讀取空的標準輸入。下游無法合併時不得重跑任何批次。

## 原始問題

- `awk` 出現 2549 次（2026-12-13，rush:console），是未覆蓋的第二大小工具。
- `xargs` 出現 443 次。

當時兩者都由外部程式執行。`xargs` 還會再啟動它所帶的程式，所以一次 `xargs` 呼叫通常有兩次以上的程式啟動。

## 範圍

**`awk`**：先找出常見的程式，只依「形狀」歸類（不記錄指令文字）。例如：

- 印出第 N 欄（`{print $N}`）。
- 以分隔字元印出欄位（`-F`）。
- 計數行數（`END{print NR}`）。
- 含某個字串的行數。

對每個被證明的形狀寫出 in-process 版本。`awk` 的語法很大，只接手這幾種固定形狀，其餘交給 `/usr/bin/awk`。

**`xargs`**：先接手 `xargs CMD` 形式，其中 `CMD` 是 rush 內建工具（例如 `xargs wc -l`、`xargs echo`、`xargs basename`）；其他情況交給外部程式。`xargs` 的分批（`-n`、`-s`）與並行（`-P`）不接手。

## 不在範圍

- `awk` 的正規表示式、變數、函式、多個 `BEGIN`/`END` 等通用語法。
- `xargs -P`、`-I`、`-n`、`-s` 及其與 `-0` 的組合交給外部程式。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] 形狀清單寫在 issue 或 `docs/`，每條形狀附一個匿名的例子（不含真實路徑或指令文字）。
- [ ] 每個接手的 `awk` 形狀，C 與 en_US.UTF-8 各與 `/usr/bin/awk` 比對 stdout、stderr、結束狀態，全部相同，含空行、缺欄位、數字與小數的輸入。
- [ ] `xargs CMD` 的接手形式與 `/usr/bin/xargs` 比對，含 `CMD` 失敗時的結束狀態。一般子程式失敗時，macOS xargs 通常回傳 1，GNU xargs 通常回傳 123。
- [ ] `RUSH_TOOL_STRICT=1` 下，接手的形狀不印出 `not an in-process form`。
- [ ] 量測：`cat f | awk '...'` 類的 pipeline 與 `awk` 單獨呼叫的 CPU 差值寫入 BENCHMARKS.md。

## 風險

- `awk` 的數字格式（`OFMT`、`CONVFMT`）與 locale 有關。接手的形狀要限制在整數與固定格式。
- `xargs` 讓被執行的命令可以是任何程式。guard 會看進 `xargs`（見 `src/guard.rs`），接手時必須保持這個檢查。
- 「形狀」的分類只看結構，不看字面值，避免把指令文字寫進 repo。
