# Rush 的效能與互動設計原則

**Agent 執行是 P0，人類 REPL 是 P1。** 同一台主機上許多 agent 並行，每次呼叫的 CPU 成本都值得檢查。人類操作的併發量低，互動功能以好用為優先。這項產品決策訂於 2026-12-16。

## 哪條路徑負擔成本

| 入口 | 需要做的工作 | 驗收重點 |
|---|---|---|
| `rush -c`、非互動腳本、管線輸入 | 解析並執行指令，保留各自的啟動與輸入語意 | 無 REPL 初始化或提示列輸出。檢查短指令的固定成本。 |
| `rush-agent`、`--agent-prefix`、`sh` / `bash` / `zsh` shim | 依呼叫形式選擇方言、檢查 guard、執行或回退 | 指令與環境相容，副作用只發生一次。量測路由、子程序和回退的成本。 |
| 互動式 `rush`、`rush -i` | 顯示提示列、編輯、補全、搜尋歷史、控制前景工作 | 指令容易看懂、修改、取消和執行。等待輸入時避免持續重畫或輪詢。 |

在 [`src/main.rs`](../src/main.rs) 和 [`src/agent.rs`](../src/agent.rs) 分流。只有進入 [`interactive::run`](../src/interactive.rs) 才需要行編輯器。`-c` 即使連著 PTY 或繼承 `RUSH_UI=compact` 也不應觸發介面工作。`-lc` 仍保留 login shell 的環境初始化。指令本身需要的 Git 或 `PATH` 查詢照常執行。

## P0 先讓 Rush 處理整條命令

先把 agent 的引號、變數展開、glob、重導、管線、工作目錄與結束狀態留給 Rush。對可以安全接手的命令，目標是讓整條請求都不需要回到 zsh、bash 或 sh。使用者明確要求的 shell 或腳本解譯器要保留其語意。

| 情況 | 執行方式 | 怎麼驗收 |
|---|---|---|
| `grep -l TODO src/**/*.rs \| sort` | zsh 方言的 glob 由 Rush 展開，再處理各段 | 比對檔名順序、沒有匹配的行為和 pipeline 狀態 |
| `find data -name '*.json' -print0 \| xargs -0 jq -r '.name' \| grep '^a'` | 保留引號內的 pattern 給 find，NUL 分隔檔名，再處理 JSON 與文字 | 檔名含空白或換行時仍完整，空輸入、錯誤和提前停止可預期 |
| 單一工具遇到複雜參數，例如 `jq --arg`，或原生 `git rm` | Rush 可直接執行對應 binary，其他段仍由 Rush 管理 | 保留 argv、PATH、環境、檔案描述符、狀態與 guard。沒有額外的 shell 解析 |
| snapshot 函式、別名或 shell 語法會改變結果 | 只接手已驗證相容的形式。必要時在副作用發生前依 guard 決定回退或拒絕 | 未知函式不可直接當成同名系統工具 |

優先驗證能互相組合的工具。管線中有外部程式也可以達成目標。完整請求若還有外層 login zsh，則只消除了部分回退，見 [020](issues/020-claude-prefix-fallbacks.md)。另記錄工具直接執行、內建、daemon、拒絕各占多少，實際案例見 [021](issues/021-agent-pipelines.md)，詳見[計數方式](daemon.md#interpreting-cpu-and-route-counters)。

## 單次呼叫的管線和程序成本

[管線合併](issues/023-partial-pipeline-fusion.md)只影響同一筆呼叫。`a | b | c` 如果只有前兩段相容，就讓 a 和 b 共用程序，把結果透過一條 pipe 送給 c。中間有外部工具時，前後兩側仍可各自合併。判斷時要看參數和資料，不能只看命令名稱。上游一旦開始讀取或執行，就不得重跑整條管線。

每次呼叫 `rush-agent` 仍會啟動程序。用實際 prefix、shim 和 login 路徑確認每筆請求啟動的程序數。計入 [daemon](daemon.md) 代為執行的工作，分開記錄遙測與 CLI 操作。

## Agent 遇到錯誤時

原生工具的訊息常有檔名、行列位置和修正建議。保留這些資訊，不再多印一份摘要。Rush 自己的錯誤可選用[單行 JSON](issues/022-agent-diagnostics.md)，先驗證能否減少分類錯誤和無效重試。單一命令的錯誤不能取代整條管線的結束狀態。合併輸出時，錯誤文字可能是下一段的輸入，預設須維持相容。

比較錯誤格式時，固定模型、任務與資料，分開量首次修正成功率、額外呼叫次數、輸出成本及每題 CPU 秒。保留原格式作為對照組。成功呼叫不應為格式化錯誤訊息做額外查詢。

## P0 如何排效能工作

先確認結果與安全性。依目標 shell 或工具比對 stdout、stderr、結束狀態和副作用，涵蓋正常與錯誤情況。保留 guard，無法證明相容的形式只在 guard 允許時回退。

先處理會讓整條管線退回 shell 的高頻原因。接著以直接執行外部程式為基準，評估內建特定參數組合或合併管線能再省下的**整機 CPU 秒**。把開發量、上游版本變動、錯誤情況、測試矩陣與維護負擔一起列入決策。若效益不足，保留原程式即可。大型 binary 的檔案大小無法直接換算成每次啟動的 CPU 成本。

**刪除規則已於 2026-12-31 改為與 zsh 一致（[#330](https://github.com/chrischeng-c4/rush/issues/330)）。** 理由：垃圾桶不釋放磁碟空間且造成困擾；代價：刪錯無法從垃圾桶救回。測試刪除時只能在測試自建的暫存目錄內執行，`HOME` 指向暫存目錄，並搭配假程式驗證執行次數。若回退使受保護目標失去檢查，先處理正確性，再計算效能收益。見 [Claude Code 2.1.348 的回退案例](issues/020-claude-prefix-fallbacks.md)。

**預估節省的 CPU 秒 = 同一期間受影響的呼叫次數 ×（改動前平均 CPU 毫秒 − 改動後平均 CPU 毫秒）÷ 1,000。**

假設某項優化讓每天 100,000 次呼叫的執行階段各省 0.2 ms，合計省 20 CPU 秒。如果它也讓每天全部 400,000 次呼叫的初始化各多花 0.01 ms，就要扣掉 4 CPU 秒，**每天淨省 16 CPU 秒**。若前後量測已包含初始化，就只計一次。

- **CPU time** 加總使用者態和核心態時間。100 條指令各用 1 CPU 秒，合計就是 100 CPU 秒。即使主機有 30 個核心，也不用除以 30。
- **實際經過時間（wall time）** 包含等待。比較相同併發量下每秒完成的呼叫數與第 95 百分位延遲（p95），用來發現排隊與資源競爭。
- **路由與覆蓋率** 幫忙定位問題。先分清楚一次 agent 工具呼叫、一次 Rush 呼叫與一段 pipeline 的命令數。只對受影響的那一群估算，避免重複計算巢狀 shim 或同一筆回退。

## 如何驗證

1. **確認實際版本。** 記錄基準版與候選版的執行檔路徑及版本或雜湊。若由 Hangar 啟動，確認 shim 實際指向哪個檔案。使用相同的 release 設定、命令組合、輸入、locale、snapshot 和併發條件。
2. **找出高頻形式。** 在觀察期開始和結束時各讀一次 `rush stats --json`，確認 daemon 沒有重啟或重設計數，再取差值。用匿名命令形式和回退原因挑樣本，報告中不列原始指令或機密。詳見[遙測](daemon.md)與[試行流程](trial-and-rollout.md)。
3. **分開量固定與整體成本。** 用 `rush -c true` 檢查短指令的啟動成本，再測實際使用的 prefix、shim、常見工具與回退形式。比較相同工作量的 CPU 總和或每次平均值。另列子程序與常駐服務的成本，避免把工作移到 daemon 就算成節省。測速度時關閉影子比對，避免把額外執行的參照命令算進去。
4. **記錄可重現的結果。** 註明觀察期間、樣本數、量測範圍、CPU 時間、吞吐量與相容性結果。中位數描述典型呼叫，估算整批成本用平均值或原始總和。若差異落在重複量測的波動內，就記為無法分辨。

現有量測工具可從 repo 根目錄建置，分別檢查一般 shell 和 Claude Code prefix。兩支工具都接受待測 Rush 的絕對路徑。

```sh
export CARGO_TARGET_DIR=/tmp/cargo-target/rush-main
cargo build --release --locked --bin rush --example bench --example agentbench
bin="$CARGO_TARGET_DIR/release"
"$bin/examples/bench" "$bin/rush"
"$bin/examples/agentbench" "$bin/rush"
```

[`bench`](../examples/bench.rs) 也會量 PTY 按鍵回應時間。[`agentbench`](../examples/agentbench.rs) 需要本機 Claude Code 的 zsh snapshot，使用最新一份執行比較。可選的 `--check` 會與 `cap run` 比較，需要可用的 `cap`。兩支工具的 CPU 表列出中位數。歷史結果見 [BENCHMARKS.md](../BENCHMARKS.md)。

### 和 zsh 比對時，zsh 自己會當掉

macOS 內建的 zsh 偶爾在結束時以 SIGSEGV 或 SIGKILL 終止（[#208](https://github.com/chrischeng-c4/rush/issues/208)）。本機（macOS 27.2）的 SIGSEGV 當機報告顯示：`exit()` 進行中有子程序結束，signal handler 又去刪除已經釋放的 job。命令因錯誤中止、而管線的子程序還沒回收時會遇到。

2026-12-22 以同一條命令交錯執行，各 1,626 次：直接執行 zsh 當 1 次，只做 `exec` 的 C 程式 1 次，先配置 8 MB 再 `exec` 2 次，經過 rush 0 次（另一輪不交錯：經過 rush 2,006 次中 7 次，直接執行 3,011 次中 0 次；發生率隨時間差變動）。交給 zsh 時的環境變數、資源限制、檔案描述子和 signal 設定也和直接執行相同。審查者另外交錯執行各 1,840 次：直接 2 次，`exec` 2 次，經過 rush 3 次。

CI 的 macOS 26.7.3 發生得更多，而且有兩種 signal。交錯執行，每次 4 個同時執行，各 5,359 次：

| 方式 | SIGKILL | SIGSEGV | 其他 |
|---|---|---|---|
| 經過 rush | 42 | 36 | SIGABRT 1 |
| 經過 rush，不寫 trace | 38 | 54 | 0 |
| 直接執行 zsh | 56 | 48 | 0 |
| C 程式 `exec` zsh | 34 | 45 | 0 |
| 先配置 8 MB 再 `exec` | 45 | 55 | 0 |

經過 rush 是 1.60%，不經過 rush 是 1.76%，看不出差別。另一輪沒有 rush 的量測（各 11,534 次）是 1.1% 到 1.2%。

還沒有解釋的：

- 系統為什麼有時用 SIGKILL。CI 的當機報告沒有完整檢查。
- 最近 38 次 CI 有 5 次因這條命令失敗，比上面的機率高。在 CI 上單獨重複這個測試 25 次，失敗 1 次（當時 SIGSEGV 已會重跑，所以不能直接和 5 次相比）。
- 那一次 SIGABRT 是哪個程式。它不在重跑規則內，再發生會照常失敗。

這些測試會用 `kill -11` 故意終止程式，所以 `~/Library/Logs/DiagnosticReports` 會多出 zsh 和 rush 的當機報告。最上層是 `__kill` 的是測試產生的；zsh 這個缺陷的最上層是 `getlinknode`。

所以 `tests/common/zsh.rs` 在「最後執行的是 zsh，而且結果是 SIGSEGV 或 SIGKILL」時重跑，最多三次，並在測試輸出（包含 CI）印出 `zsh crashed`，以及是直接執行還是經過 rush。如果之後幾乎都是經過 rush，就要重查。連續三次都當、同一個測試超過五次、其他 signal，或 Rush 自己執行時當掉，都照常算失敗。

## P1 如何驗收

用日常操作驗證。按 Tab 時可以搜尋路徑和列出候選說明，調整視窗大小時可以重排提示列。保留有助於操作的配色與提示，優先解決按鍵延遲、誤執行、游標錯位和草稿遺失。

- 在窄視窗輸入中文、貼上多行，再縮放視窗，確認游標和輸入內容仍一致。
- 驗證精簡介面設計時，輸入 `git s` 後按 Tab，選取 `status` 並按 Enter，確認只填入文字。按 Ctrl-R 搜尋歷史，再用 Ctrl-G 還原草稿與游標。
- 確認 Ctrl-C、Ctrl-Z、`PS1`、`PS2` 和 OSC 133 仍正常。改到共用入口時，也用連著 PTY 的 `-c` 測試輸出，確認沒有額外的提示列、配色或終端控制序列。
