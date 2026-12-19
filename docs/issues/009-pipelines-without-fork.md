# 009 無 fork 的 pipeline

- 優先級：P2，後續工作見 [023](023-partial-pipeline-fusion.md)。
- 依賴：004、005、008、010

## 版本邊界

基準版 `2474c31` 以 `try_run_fused_pipe` 嘗試整條合併，段間仍會使用 pipe 或匿名暫存檔。中間輸出超過 16 MiB 時會改走一般管線。先前的 [021](021-agent-pipelines.md) 限制 xargs 只能出現在尾端，以免重跑子程序。

[023](023-partial-pipeline-fusion.md) 改成先驗證接收資料的段落，在記憶體中分批傳遞。整條無法合併時仍可分組，保留必要的管線邊界。見[分組邏輯](../../src/shell/fusion.rs)和[實際管線測試](../../tests/partial_fusion.rs)。下文保留初始設計和歷史估算。

## 原始問題

早期由 pipeline 的每一段各自執行。in-process 的工具在 fork 出來的子 process 裡執行，所以每段都有一次 fork 與 pipe。省下的是**每個屬於工具的段一次 fork**，不是每個 pipeline 一次。每次約 1 ms（2026-12-12 的 BENCHMARKS.md 量到的 in-process 與外部程式差值是 1.1–1.9 ms，兩者成本相近）。

2026-12-13 的數字（rush:console）：51,335 個 call 含 pipeline；45.5% 的 pipeline 每一段 rush 都有，94.9% 除第一段外每一段都有。也就是說大部分 pipeline 都是 in-process 段的串接，可以在一個 process 中完成。

早期設計參考 cap 的固定組合。Rush 的執行判斷見 [README](../../README.md#管線合併)。

## 範圍

先做最常見的形狀（順序依出現次數，形狀由 001 的模式確認）：

1. `grep … | head`
2. `cat … | head`
3. `grep … | cut`
4. `grep … | grep … | head`
5. `ls … | head`

做法：pipeline 的段若全都是 in-process 工具，且形狀在清單內，在同一個 process 中依序執行，中間的資料用記憶體傳遞，不建立 pipe。

必須保持的行為：

- **提早結束**：`head` 讀夠之後，上游停止（與 SIGPIPE 的行為一致）。
- **`pipefail`**：與 `set -o pipefail` 的結束狀態規則一致。
- **stderr 的順序**：各段的 stderr 與原本的 pipeline 相同。
- **大型資料**：超過記憶體上限時，行為交給分段處理（不一次讀入整個檔案，或設定上限後交給原本的 pipeline）。
- **`tee`、`cat` 這類讀取同一 stdin 的命令**：不合成。

## 不在範圍

- 非固定形狀的 pipeline。
- 含 `xargs`、`awk`（除非 005 已接手且形狀清單中有）的 pipeline。
- 互動模式的 pipeline（互動模式不用內建工具）。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] 合成的每個形狀，與分段執行比對 stdout、stderr、結束狀態，C 與 en_US.UTF-8，包含：`head` 提早結束、上游錯誤、`pipefail` 開與關。
- [ ] 大型輸入（至少 30,000 行）與 `head` 提早結束的組合，輸出與分段執行相同；上游的 `wc -l`（若有）與分段執行相同。
- [ ] 合成執行的 process 數量：`ps` 或測試計數確認，少於分段執行。
- [ ] 量測：每個形狀的 CPU 時間與分段執行的差值，寫入 BENCHMARKS.md。
- [ ] 001 的模式可以報告「會被合成」的 pipeline 比例。

## 風險

- 提早結束的時機與 SIGPIPE 的關係很細。這是 README 已記錄的「已知差異」類型（見 README 的「已知差異：提早停止時讀取的量」）（提早停止時讀取的量）。合成之後，這些差異可能改變，必須重新比對。
- 記憶體上限若設得不當，大型輸入會失敗。
- 合成會讓 stderr 的順序改變，要測試。
