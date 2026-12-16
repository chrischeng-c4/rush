# 021 讓 agent 在 Rush 裡組合搜尋、檔名和 JSON

**P0 · 2026-12-16**　先減少整段回退到 zsh、bash 或 sh。Rush 負責 shell 語意與各段之間的資料傳遞。直接執行必要的原生 CLI 可以達成這個目標。內建哪些形式另依淨 CPU 收益、工程量與維護成本決定。

## 驗證過的組合

- `grep -l TODO src/**/*.rs | sort`。在 zsh 方言展開遞迴 glob，保留引號、隱藏檔、無匹配與錯誤語意。
- `find data -type f -name '*.json' -print0 | xargs -0 jq -r '.name' | grep '^a'`。檔名可能含空白、單引號、反斜線、中文或換行。NUL 才是檔名邊界。
- `jq -r '.items[] | select(.active) | .name' config.json | grep '^a' | head -n 2`。區分 jq 過濾器內的管線與 shell 的管線。複雜過濾器可直接交給 jq。
- `git --version | grep '^git version'`。允許內建與外部工具混用。原生 `git rm` 由 Git 管理 index 和工作區，與 Rush 的直接刪除規則分開。

## 量測版本的執行邊界

以下以 `4e6549d` 為基準，安裝中的 Rush 可能是其他版本。先辨識 [Claude 的 prefix 與自測](020-claude-prefix-fallbacks.md)，再檢查整段命令。尚有外層 login zsh 時，內層成功不能算作整筆請求都避開了 shell。

| 環節 | 由 Rush 處理 | 交給原工具或 shell 的條件 |
|---|---|---|
| 檔名展開 | zsh 方言的 `*`、`?`、方括號集合、`**/`。有 `nocaseglob` 時保留每層目錄的實際拼法，方括號集合仍區分大小寫。有 `numericglobsort` 時按數字段比較，值相等時按原本的 locale 排序 | 帶這些選項的快照只接手 `echo`、`printf`、`cat`、`grep`、`head`、`tail`、`wc`、`ls` 和 `jq` 的普通字面樣式。動態樣式、刪除目標、仍在作用的 extendedglob 與跟隨連結的 `***` 保留原檢查 |
| find | 一個以上的字面起點，`-name`、`-iname`、`-type f/d/l`、`-mindepth`、`-maxdepth`，最後可用 `-print` 或 `-print0` | 無函式時，其他形式依 PATH 選用實際工具。有 Claude 函式時，僅接手符合完整範本的唯讀形式，詳見下文。guard 仍拒絕 `-delete` |
| grep | 保留 [002](002-grep-many-files.md) 與 [README](../../README.md#agent-prefix-mode) 的輸入、旗標、路徑和輸出限制 | 非一般文字、特殊目錄、共用輸入等仍可能只讓這一段交給原函式。檢查 trace 有沒有額外的 `grep` 紀錄 |
| xargs | `-0` 以 NUL 分隔資料。只接手可確認路徑的 echo、cat、grep、wc、jq、head、tail、basename、dirname。原生工具的選項仍由該工具解讀 | `-n`、`-P`、`-I` 或自訂子命令直接執行 xargs。累計資料與初始參數達 64 KiB、分隔符數加初始參數數達 4,096，或資料非 UTF-8 時，已讀與剩餘原始位元組只交接一次 |
| jq | 保留 [006](006-jq-subset.md) 的小型查詢。多個一般檔案作為單一輸入流，不插入分隔字元 | 多檔合計輸入或暫存輸出超過 1 MiB、混用 stdin、無法開檔、解析或求值失敗時，輸出前交給原生 jq。複雜查詢直接啟動 jq。保留工具診斷、`-e` 狀態和錯誤位置 |

Claude 的兩種 find 範本都使用 helper 內的 `bfs`。Rush 比對函式、路徑與參數後，依原順序檢查兩個執行檔，用 `argv[0]=bfs`、`-S dfs` 和 `-regextype findutils-default` 執行。保留原函式對 Containers、Group Containers 的排除條件和提示，包含 `-print0` 不加排除的例外。兩個 helper 都不可執行時，依 PATH 執行 find。原函式將大於 127 的狀態換成 2。未知定義或未驗證的參數在執行管線前依 guard 決定能否退回 zsh。

本頁量測版本的 `find … -print0 | xargs -0 jq …` 可以避免 shell 回退，段間仍使用 pipe。後續的 [023](023-partial-pipeline-fusion.md) 在相容時可以整條合併。Claude 的原生 bfs 仍保留自己的程序與輸出 pipe。xargs 不會重複啟動同一批子命令來嘗試合併。命令替換 `$(find ...)` 也要走相同的函式路由。不要用命令替換保存 NUL 分隔的檔名，請直接串接管線。

## 路由驗證

2026-12-16 以 24 份本機 zsh 快照做 `--agent-coverage` 分類，只讀取快照來建立索引，沒有執行其內容。固定使用合成命令和停用 extendedglob 的 Claude 前置設定。樣本均含 `nocaseglob` 與 `numericglobsort`。

| 命令 | 基準版由 Rush 接手 | 候選版由 Rush 接手 |
|---|---:|---:|
| `true` | 24 / 24 | 24 / 24 |
| `find src -name '*.rs' \| sort` | 0 / 24 | 24 / 24 |
| `find … -print0 \| xargs -0 jq … \| grep … \| sort` | 0 / 24 | 24 / 24 |
| `grep -l TODO src/**/*.rs \| sort` | 0 / 24 | 24 / 24 |
| `jq -r '.name' data/*.json \| grep '^a' \| sort` | 0 / 24 | 24 / 24 |

這是固定案例的靜態路由，不代表全機的命中率或 CPU 收益。實際執行以隔離目錄、合成快照與本機 helper 比對。另以合成檔名比對 126 組 glob，以直接呼叫和 xargs 比對 56 組 jq 檔案輸入。CLI 的 `status=in-process` 是候選形式，實際資料仍可能觸發原生工具。已知的 Claude find 會顯示 `status=external`。

## 驗收

1. 用一次性資料夾比對 stdout、stderr、狀態、工作目錄與執行次數。測 C 與 en_US.UTF-8、空輸入、錯誤 JSON、無匹配、pipefail 和下游提早結束。
2. 透過 agent prefix 與 zsh shim 核對整條命令的路由。對宣稱內建的形式加測 `RUSH_TOOL_STRICT=1`。只要求直接執行原程式的形式不用 strict 判定成敗。
3. 依 [003c](003c-snapshot-functions-and-aliases.md) 驗證 snapshot 函式。保留 Claude find 的工具選擇、搜尋範圍、順序與結束狀態。未知定義、未驗證選項和具有副作用的形式不得以同名工具逕行取代。
4. 依 [005](005-xargs-and-awk-subset.md) 檢查 xargs 組出的子命令與 guard。不可因改用外部工具或重試而重複執行副作用。依 [006](006-jq-subset.md) 比對 jq 的輸出與錯誤。
5. 用相同的 release 負載量測 CPU、經過時間與吞吐量。單獨報告一般短指令的共用成本，區分 shell 回退、直接執行外部程式與管線合併。

## Release 實測

2026-12-16，macOS arm64、Rust 1.99.1、zsh 5.9、`/usr/bin/jq` 1.7.1-apple、Claude Code 2.1.348。兩版均用 `cargo build --release --locked --bin rush`，以 `rush-agent` 為 argv[0]。表中每格為基準版 → 候選版。

| 版本 | 原始碼 | 受測執行檔 SHA-256 |
|---|---|---|
| 基準版 | `4e6549d` | `8aebba8e59d1a29d044f31b020f84a0b88c8897d83cab6025817146189d352a8` |
| 候選版 | `62dd2e2`，與 `3a1952a` 的執行檔原始碼一致 | `feddf88b5ed39be76f2480d06761491f6d3bda0aa8148041ef3bafd64d9d549f` |

使用獨立 HOME、工作區、暫存目錄與 C locale，沒有連接現用 daemon。合成快照有 Claude 的 find、grep 函式與上述 glob 選項。以本機 Claude 執行檔提供搜尋 helper。每輪每組預熱 4 次，單路隨機交錯，兩次各跑兩輪。前兩輪用原始量測腳本，後兩輪用整理後的腳本重新建立相同負載。對每個受測程序用 `wait4` 取得 user 加 system CPU，經過時間從 `posix_spawn` 到等候結束。每秒呼叫數由總樣本數除以總經過時間。配對數等於每版量測次數。

| 命令與環境 | 配對 | 平均 CPU ms | 平均經過 ms | p95 經過 ms | 每秒呼叫數 |
|---|---:|---:|---:|---:|---:|
| find + jq，有快照 | 128 | 35.086 → 14.554 | 37.18 → 20.51 | 74.93 → 36.73 | 26.90 → 48.77 |
| glob + jq，有快照 | 160 | 20.590 → 4.980 | 28.05 → 8.92 | 47.53 → 12.21 | 35.64 → 112.13 |
| glob + grep，有快照 | 160 | 18.329 → 4.287 | 27.99 → 9.71 | 46.35 → 21.38 | 35.73 → 102.98 |
| find + jq，無快照 | 160 | 10.169 → 5.516 | 16.26 → 9.54 | 22.96 → 13.52 | 61.49 → 104.84 |
| glob + grep，無快照 | 192 | 2.796 → 2.839 | 7.05 → 7.84 | 12.60 → 20.18 | 141.84 → 127.58 |
| `true`，有快照 | 384 | 2.338 → 2.348 | 6.12 → 6.30 | 9.84 → 8.27 | 163.50 → 158.78 |
| `true`，無快照 | 480 | 2.136 → 2.132 | 5.97 → 6.06 | 10.45 → 10.63 | 167.56 → 164.89 |

固定資料為 13 份 JSON 和 12 份 Rust 原始碼，包含空格、中文及換行檔名。三條管線依序為下列形式。

```sh
find data -type f -name '*.json' -print0 | xargs -0 jq -r '.name' | grep '^a' | sort
jq -r '.name' data/*.json | grep '^a' | sort
grep -l TODO src/**/*.rs | sort
```

有快照的三組平均 CPU 分別減少 **58.5%、75.8%、76.6%**。第一組四輪各省 18.95、16.69、22.59、23.89 ms。以平均差估算，100 次相同管線約省 2.05 CPU 秒。無快照的 glob + grep 平均多花 0.043 ms，p95 經過時間也較長。`true` 的 CPU 差異在 0.01 ms 內。這些對照組沒有一致的加速。結果只適用於這批負載，不含外層 login、模型或常駐服務，不能直接推估整機尖峰吞吐量。

## 重現與測試

在專案根目錄執行。使用兩份獨立的 release 執行檔。[量測腳本](../../scripts/bench-agent-pipelines.py)從測試資料建立合成快照，不需載入個人的 shell 設定。預設取用 `~/.local/bin/claude`，也可傳入 `--claude` 指定提供 bfs 與 ugrep 的本機執行檔。加上 `--verify` 只檢查路由、輸出和工作目錄。省略時會跑兩輪。

```sh
python3 scripts/bench-agent-pipelines.py "$BASELINE_RUSH" "$CANDIDATE_RUSH" --verify
python3 scripts/bench-agent-pipelines.py "$BASELINE_RUSH" "$CANDIDATE_RUSH"
cargo test --locked --test agent_pipelines --test agent_find --test agent_diagnostics --test claude_rm_probe
```

本機完整測試使用 `--locked --offline --no-fail-fast`、兩個編譯工作及單一測試執行緒。36 個測試執行檔共 303 項通過、0 項失敗、2 項按原設定忽略（長版隨機命令與搜尋矩陣）。以 Rust 隨附的 `llvm-profdata` 和 `llvm-cov` 統計 `src/`，49,906 / 52,508 行覆蓋，為 **95.04%**。這是本機結果，GitHub 的 [CI](../../.github/workflows/ci.yml) 另用 cargo-llvm-cov 檢查。另見 [022 的錯誤格式實驗](022-agent-diagnostics.md)。
