# rush 路線圖：agent 的命令在 rush 內完成，最後 100% 替換

**2026-12-16 更新**　階段 9 優先實作 [022 Google 生態系](issues/022-google-cli.md)。舊數據保留原量測日期，歷史的零覆蓋率不代表目前支援狀態。

原始狀態日期為 2026-12-13。來源：`rush:console` 的量測（只有總數，沒有指令文字），以及 repo 內的 [README.md](../README.md) 與 [BENCHMARKS.md](../BENCHMARKS.md)。標示「2026-12-12」的數字來自 BENCHMARKS.md；標示「2026-12-13」的數字來自 rush:console；由其他數字推算的寫「粗估」；沒有量到的寫「未量測」。

## 0. 目標（2026-12-13，使用者決定）

rush 要 **100%** 替換以下 agent 使用的命令：

- zsh、bash 與 sh（agent 的 Bash tool call，以及 agent 直接啟動的 `bash`、`sh`；hook 與 status line 用的 `/bin/sh -c` 也在內）。參照的 shell 是使用者實際使用的 shell：本機是 zsh，bash 呼叫的參照是 bash（見 [019](issues/019-bash-and-sh.md)）。
- 小工具（`sleep`、`cp`、`date` 等，見議題 003 至 010）
- `git`
- `gh`
- `glab`
- `gcloud`、`gws`、`gsutil`、`kubectl`、`kustomize`（階段 9，2026-12-16）

不改寫：script 語言（`python3`、`perl`、`node` 等）與建置程式（`cargo`、`uv`、`docker` 等）。rush 直接啟動它們。

這個決定取代舊版「`git` 與 `gh` 不是目標」的說法。

**100% 是終點，不是每個階段的目標。** 規則：

1. 在某個形式被證明結果相同之前，**原來的程式執行它**。這叫做回退（fallback）。
2. 回退只在 trace 顯示 **14 天**沒有使用它，且使用者同意時才移除。
3. 99% 是途中的一步：M1 的 99% 是階段 2 的出口，見第 2 節。

### 設計原則：開箱即用（2026-12-13，使用者決定）

rush 開箱即用：需要的設定越少越好，agent 不需要知道 rush 的存在也能使用它。

1. **agent 寫出的命令與以前相同。** agent 不需要知道 rush 會執行它：沒有新語法、沒有特殊旗標，prompt 或 skill 文字裡不提 rush。
2. **agent 模式不需要設定檔。** 預設值必須正確。rush 自己找到需要的東西：snapshot、`PATH`，以及 `git`、`gh` 既有的設定與登入。不要求使用者提供第二份。
3. **新的設定需要理由。** 只有在正確的預設值不可能時，才新增設定。現有的環境變數 `RUSH_EXTERNAL`、`RUSH_AGENT_TRACE`、`RUSH_TOOL_STRICT` 只供測試與找錯用，不是一般使用。
4. **rush 無法執行時，自己改用原來的程式**，輸出與訊息和 agent 今天會看到的相同。agent 不需要選擇，也不需要重試。
5. **開啟與關閉 Claude Code 的 rush 各是一步。** 今天要設 `CLAUDE_CODE_SHELL_PREFIX` 與名為 `rush-agent` 的連結（或 `--agent-prefix`）。目標是一個命令開啟、一個命令關閉，會先顯示變更，只在使用者執行時才改設定檔。見 [008](issues/008-trial-and-rollout.md)。
6. **Claude Code 更新不需要人工處理。** 今天 `GREP_FUNCTION_HASH` 要手動改。目標是 rush 自己處理更新後的 function；在證明之前，回退保留。見 [008](issues/008-trial-and-rollout.md)。

每個議題的驗收條件都有一條：「不需要任何設定，且 agent 寫的命令不因此改變。」

## 1. 目標與理由

使用者在同一台機器上同時跑數百個 agent。agent 的命令應該：

1. **結果相同**：stdout、stderr、結束狀態與原本的程式一致（C 與 en_US.UTF-8 locale 都要一致）。
2. **總 CPU 較少**：每個命令省下啟動 zsh 與載入 snapshot 的成本，以及啟動 `git`、`gh`、`gcloud` 等程式的成本。
3. **覆蓋率較高**：更多命令在 rush 內執行，而不是交給 zsh 或外部程式。

三者的順序不能換。結果不同的加速不算完成。

每次 Bash tool call 經 zsh 執行時，依 2026-12-12 的 agent path 量測，CPU 約 12.9–16.6 ms（`true`，zsh + snapshot）；由 rush 執行同一個指令約 2.3 ms。換句話說，每個留在 zsh 的呼叫多花約 10–14 ms CPU。數百個 agent 同時執行時，這個數字會累積起來。

## 2. 怎麼量

有兩個數字（M1、M2），另有一個範圍外的群組。兩者的目標都是 100%。

**M1：Bash call 不啟動 zsh、bash 或 sh 的比例。目標 100%；99% 是階段 2 的出口。**
- 現況：**≥ 58.3%**（2026-12-13，6,000 筆 Bash call，只做路由、不執行，只算 zsh 路線）。這是下限：測試資料夾裡缺的檔案被算成「未接手」。bash 與 sh 的路線**未量測**（見 019）。
- 由 rush 直接啟動的程式（`git`、`gh`、`cargo`、`python3` 等）不經 zsh，所以算在 M1 內。

**M2：屬於 shell 語法、小工具、`git`、`gh`、`glab`、`gcloud` 與階段 9 新增的四個 CLI 的命令，在 rush 內執行的比例（按形式計算）。目標 100%。**
- 分母不含 script 語言與建置程式（見第 0 節）。
- 現況（shell 語法與小工具，只按命令名稱計算，2026-12-13）：**94.6%**。
- 按形式（實際使用的參數）計算的數字**未量測**，一定更低。[議題 001](issues/001-measure-coverage-by-form.md) 會量這個數字。
- `git`、`gh`、`glab`、`gcloud` 目前由 rush 直接啟動，不是 rush 內的程式，所以它們在 M2 的比例是 0%（按名稱）。按形式：未量測。
- 小工具的 99% 是階段 3 的出口。依 rush:console 的計算（2026-12-13，按名稱）：
  - 第 3.2 節列出的前 14 個小工具全部加入：**99.04%**。其中 `ps` 與 `perl` 不在本計畫的小工具內（`perl` 屬於不改寫的 script 語言）。
  - 不含 `ps` 與 `perl`：約 **98.7%**。
  - 再加上 `shasum`、`df`、`mv`、`chmod`、`tee`：約 **99.06%**。
- 這些都是按名稱的數字。按形式仍要由 001 量。

**範圍外：script 語言與建置程式。**
- `python3`、`perl`、`node`、`cargo`、`uv`、`docker` 等，占全部命令的一部分（「其他」群組，27%，還含專案 script 與計數腳本誤讀的字詞）。
- rush 直接啟動它們，不經 zsh，所以在 M1 中算數。
- rush **不改寫**它們，所以不計入 M2。

## 3. 資料

來源：2026-12-13 的 rush:console 量測。期間 14 天，截至 2026-12-13；85,976 筆 Bash call，408,291 個命令。只有總數，沒有指令文字。

### 3.1 全部命令的分類

| 類別 | 占比 |
|---|---:|
| rush 有的工具（in-process 或 rush 內建） | 50.0% |
| rush 有的 shell builtin | 19.1% |
| rush 沒有的小工具 | 3.9% |
| 其他（script 語言、建置程式、專案 script、誤讀的字詞） | 27.0% |

### 3.2 rush 沒有的小工具（次數，2026-12-13）

| 工具 | 次數 | 工具 | 次數 |
|---|---:|---|---:|
| `sleep` | 2664 | `base64` | 670 |
| `awk` | 2549 | `pgrep` | 604 |
| `jq` | 1447 | `timeout` | 504 |
| `cp` | 1402 | `ps` | 500 |
| `date` | 864 | `perl` | 468 |
| `xargs` | 443 | `rm` | 377 |
| `diff` | 362 | `du` | 351 |
| `shasum` | 289 | `lsof` | 273 |
| `df` | 251 | `mv` | 182 |
| `chmod` | 153 | `tee` | 147 |

前 14 個（`sleep` 到 `du`）加入後，按名稱的覆蓋率是 **99.04%**（見第 2 節，含 `ps` 與 `perl`）。

### 3.3 常見的前端命令與 pipeline

- `grep` 出現在 45% 的 call；`git` 20%；`gh` 19%；`python3` 14%；`cargo` 10%。
- **pipeline**：51,335 個 call 含 pipeline。其中 45.5% 的 pipeline 每一段 rush 都有；94.9% 的 pipeline 除第一段外每一段 rush 都有。

### 3.4 git、gh、gcloud、glab（2026-12-13）

使用次數（14 天）：`git` 33,394、`gh` 29,580、`gcloud` 411、`glab` 0。

**啟動的 CPU（ms，中位數，load average 約 20）**

| 命令 | CPU |
|---|---:|
| `gcloud --version` | 357.1 |
| `gh --version` | 54.4 |
| `git --version` | 8.4 |
| `/usr/bin/true` | 1.7 |

**單次命令的 CPU（ms，同一台機器，repo 有 247 個檔案）**

| 命令 | CPU |
|---|---:|
| `git rev-parse HEAD` | 9.3 |
| `git status --short` | 13.7 |
| `git log --oneline -20` | 11.4 |
| `git diff --stat` | 10.2 |
| `gh pr list --limit 5` | 88.8（CPU）；546.1（wall） |

`gh pr list` 的 wall time 大部分是網路。所以 `gh` 的加速主要在 CPU 與啟動成本，網路部分取決於 D4 的 HTTPS 做法。

**使用的分布**

- `git`：show 13%、diff 12%、status 11%、log 11%、fetch 9%、grep 7%、commit 6%、push 5%、add 5%、ls-tree 4%、switch 3%、checkout 3%、rev-parse 2%；branch、worktree、ls-files 各 1%。
- `gh`：issue view 22%、api 18%、pr view 9%、pr checks 9%、issue list 9%、run view 5%、pr create 4%、issue comment 4%、run list 3%、issue create 3%、pr merge 3%、pr list 3%、issue edit 2%；issue close、pr diff、run watch 各 1%。
- `gcloud`：auth print-access-token 29%、config get-value 27%、container node-pools 7%、container clusters 6%、storage buckets 6%。
- `glab`：0 次。

**14 天內 rush 全部執行時，CPU 節省的上限（粗估，不是量測）**

| 來源 | 上限（粗估） |
|---|---:|
| `gh` | 約 1,500 s |
| `git` | 約 270 s |
| `gcloud` | 約 150 s |
| zsh | 約 900 至 2,100 s |

這些數字沒有扣除 rush 內執行的成本，只用來排順序，不能當作承諾。

### 3.5 每個 call 的 CPU（ms，中位數，zsh 與 rush，2026-12-13）

| 命令 | zsh | rush |
|---|---:|---:|
| `true` | 14.4 | 3.0 |
| `grep file \| head` | 29.3 | 4.4 |
| `grep \| cut \| head` | 31.7 | 5.2 |
| `cat \| grep \| sort \| uniq` | 31.2 | 5.5 |
| `git log \| head` | 22.7 | 10.2 |

量測時 load average 約 14–22，機器有 10 個核心。

同一類數字在 repo 內的 agent path 量測（2026-12-12，見 BENCHMARKS.md）：`true` 12.91 ms（zsh + snapshot）對 2.27 ms（rush prefix）；`grep -n needle big.txt` 22.59 對 2.52。兩組數字的量測時間與條件不同，不要混用。

### 3.6 zsh 的原因（6,000 筆樣本，2026-12-13）

| 組別 | 占全部 call | 處理議題 |
|---|---:|---|
| Claude Code 的 `grep` function（snapshot 的 function，見 README） | 35.4%（2126 筆） | [002](issues/002-grep-many-files.md) |
| 命令名稱不是字面值（變數） | 3.1%（184 筆） | [003b](issues/003b-command-name-from-variable.md) |
| `find`、`diff`、`g`、`pkill`、`rg` 等，作為 snapshot 的 function 或 alias | 1.4%（83 筆） | [003c](issues/003c-snapshot-functions-and-aliases.md) |
| shell 語法：`${...}`、`<(...)`、陣列、`[[ ]]`、brace expansion、`**`、MULTIOS | 0.8%（46 筆） | [003a](issues/003a-zsh-syntax.md) |
| zsh 的命令：`which`、`source`、`time`、`setopt`、`typeset`、`.` | 0.7%（41 筆） | [003d](issues/003d-zsh-builtins.md) |
| 最後一段會改變 shell | 0.1%（7 筆） | [003e](issues/003e-last-pipeline-command.md) |
| 合計 | 41.5%（2487 筆） | |

前兩組（`grep` function 與命令名稱是變數）由 002 與 003b 接手之後，剩下約 **2.95%**（2487 − 2126 − 184 = 177 筆）仍經 zsh；也就是約 97% 的 call 不經 zsh。要到 100%，003a 至 003e 都要做。

**回退的代價（2026-12-12，BENCHMARKS.md）**：`which git` 在 agent path 上，zsh + snapshot 是 13.55 ms，rush prefix 是 15.93 ms。rush 先判斷、再交給 zsh，會比直接用 zsh 多花約 2.4 ms。所以「交給 zsh」不是免費的，要減少回退。

## 4. 每個內建命令與回退的規則

1. **比對結果**：與系統程式比較 stdout、stderr、結束狀態，C 與 en_US.UTF-8 兩種 locale，包含錯誤情況。
2. **只有證明過的形式在 rush 內執行**。其他形式在做任何 I/O 之前交給真正的程式。
3. **尊重 `PATH`**：`PATH` 前面有同名程式時，執行那個程式。
4. **`RUSH_EXTERNAL=1` 保留**，只供測試與找錯（見設計原則 3），不是一般使用的開關。
5. **guard 必須仍能看到會刪除、覆寫或改變公開資料的命令**。注意：現在的 guard（`src/guard.rs`）只擋 `sudo`、`doas`、`dd`、`diskutil`、`mkfs*`、目標在 Git root 之外的 `rm`/`rmdir`/`unlink`、`find -delete`、`git reset --hard`、`git clean -f`。它**不擋** `mv` 覆寫、`chmod`，也不擋 `>` 覆寫檔案（`redirs` 只檢查 word 與 here-doc）。`git push --force`、`git branch -D`、`gh pr merge`、`gh issue close` 等也還不在 guard 內。issue 007 要先決定 `mv` 與 `chmod` 的處理；015 與 016 要決定寫入命令的 guard 規則。
6. **不新增 crate，除非使用者決定**（見 D4）。
7. **互動模式保留外部程式**。互動模式的每個命令都是獨立 process，才能用 Ctrl-C 與 Ctrl-Z。
8. **agent 模式與 zsh 的結果必須相同**。目前有數項不同（glob、排序、BOM），由 [011](issues/011-agent-mode-differs-from-zsh.md) 處理。在 011 完成之前，agent 不使用 rush。
9. **回退**：未證明相同的形式由原來的程式執行。回退的移除條件見第 0 節：trace 顯示 14 天沒有使用它，且使用者同意。回退不是完成；100% 才是完成。
10. **認證（D5 決定前）**：`gh`、`glab`、`gcloud` 只使用既有的登入；不印出、不儲存 token，也不寫入 trace。
11. **寫入命令**（`git` 寫入與網路、`gh` 寫入、`gcloud` 寫入）：每個命令各自有對一次性 repo 的測試，並有使用者對該命令的決定，才在 rush 內執行。會遺失工作或改變公開資料的命令，測試最嚴格，且 guard 必須看得到。
12. **script 語言與建置程式不改寫**：rush 直接啟動 `python3`、`perl`、`node`、`cargo`、`uv`、`docker` 等。

## 5. 階段與順序

### 5.1 階段

| 階段 | 內容 | 出口條件 |
|---|---|---|
| 1 正確 | 002 grep 固定順序、011 與 zsh 的差異（含 bash 呼叫交給 bash）、001 量測。008 步驟 1 在本階段結束後開始 | 已知沒有差異；按形式的覆蓋率已知 |
| 2 不用 zsh | 008 步驟 1（一個 session，階段 1 之後開始），然後 003（a 至 e）與 019（bash 與 sh），最後 008 的步驟 2 與 3 | 試行中至少 99% 的 Bash call 不經 zsh；然後 14 天為 0 |
| 3 小工具 | 010 先，然後 004、005、006、007 | 至少 99% 的小工具呼叫在 process 內執行 |
| 4 `gh` 讀取 | 012 基礎（HTTPS、登入、JSON 輸出，`--json`、`--jq`、`--template`）、013 讀取命令 | agent 使用的所有 `gh` 讀取命令都在 rush 內 |
| 5 `git` 讀取 | 014：`rev-parse`、`ls-files`、`ls-tree`、`branch`、`status`，然後 `show`、`diff`、`log`、`grep` | agent 使用的所有 `git` 讀取命令都在 rush 內 |
| 6 寫入 | 015 `git` 寫入與網路（`add`、`commit`、`switch`、`checkout`、`worktree`、`fetch`、`push`）、016 `gh` 寫入（`pr create`、`issue comment`、`pr merge` 等） | 每個命令有自己對一次性 repo 的測試，並有使用者的決定 |
| 7 其餘 | 017 `gcloud`（先 `config get-value`、`config list`，其餘依使用）、018 `glab`（14 天無使用，最後） | 依使用量 |
| 8 更快 | 009 無 fork 的 pipeline | 依 009 |
| 9 Google 生態系 | [022a–l](issues/022-google-cli.md)，依賴 001、010、012、017 | 首批五個 P0 唯讀或本機渲染逐項比對，後續擴大實際形式覆蓋 |

階段 2 的出口是整個階段的出口，不是 008 步驟 1 的出口。

### 5.2 順序表

順序由 `rush:console` 排定。同一階段內的順序依列出的順序。

| 順序 | 階段 | 議題 | 效果 | 大小 | 依賴 | 狀態 |
|---:|:---:|---|---|---|---|---|
| 1 | 1 | [001 依形式量測覆蓋率](issues/001-measure-coverage-by-form.md) | 量出 M2 的真實數字；不改執行結果 | 小 | — | 已完成（`src/form.rs`、`--agent-coverage`、`rush stats`） |
| 2 | 1 | [002 grep 多檔與資料夾](issues/002-grep-many-files.md) | 多檔與 `-r` 的 grep 不再交給 zsh；依 D1 固定順序 | 中 | D1（已決定） | 已完成（`LazyWalk` D1 固定順序 + 立即 flush） |
| 3 | 1 | [011 agent 模式與 zsh 不同的結果](issues/011-agent-mode-differs-from-zsh.md) | 修正 glob、排序、BOM 等差異；bash 呼叫交給 bash；差分測試找出同類問題 | 中 | — | 已完成（`Flow::NoMatch`、`strcoll`、BOM、`snapshot-bash-`） |
| 4 | 2 | [008 試行與推出（步驟 1：一個 session）](issues/008-trial-and-rollout.md) | 一個 session 開始使用 rush，記錄 trace；步驟 2、3 依 008 的條件 | 中 | 001、002、011 | 已完成（`src/rollout.rs` `rush agent on/off/status`、`RUSH_AGENT_COMPARE=1`、`scripts/check-claude-snapshot.sh`、`docs/trial-and-rollout.md`） |
| 5 | 2 | [003 替換 zsh 的其他原因（總表）](issues/003-fewer-zsh-fallbacks.md) | 拆為 003a 至 003e；順序依 008 步驟 1 的 trace | 大（拆分） | 001、011 | 已完成（003a 至 003e 全部完成，`tests/zsh_fallbacks_parity.rs`） |
| 6 | 2 | [003a zsh 語法](issues/003a-zsh-syntax.md) | `${...}`、`<(...)`、陣列、`[[ ]]`、brace、`**`、MULTIOS | 中 | 001、011 | 已完成（`parser::parse_zsh`、修飾子/`:offset`、`[[ ... ]]`、brace、`**/`; MULTIOS/process-sub/陣列維持回退） |
| 7 | 2 | [003b 命令名稱是變數](issues/003b-command-name-from-variable.md) | 184 筆（3.1%） | 小 | 001、011 | 已完成（`Check::lit_vars` 控制流追踨 + `guard::deny_argv` 展開後強制檢查） |
| 8 | 2 | [003c snapshot 的 function 與 alias](issues/003c-snapshot-functions-and-aliases.md) | `find`、`diff`、`g`、`pkill`、`rg` 等；rush 執行 snapshot 的 alias 與 function；更新後的 function 處理 | 大 | 001、011 | 已完成（`KNOWN_GREP_VERSIONS` 雙版本 fixture + 無害 `diff` alias，未知回退 `function not known`） |
| 9 | 2 | [003d zsh 的內建命令](issues/003d-zsh-builtins.md) | `which`、`source`、`time`、`setopt`、`typeset`、`.` | 中 | 001、011 | 已完成（`builtins::zsh_which`、`typeset`、`setopt`；`source`/`.`/`time` 維持 zsh 回退） |
| 10 | 2 | [003e 最後一段改變 shell](issues/003e-last-pipeline-command.md) | `cd`、`export` 等 | 小 | 001、011 | 已完成（`opts.zsh` 啟用 zsh `LASTPIPE`，最後一段於 shell process 內執行） |
| 11 | 2 | [019 bash 與 sh](issues/019-bash-and-sh.md) | rush 依 invocation 選 zsh、bash、sh 規則；bash 與 sh 的已知差異；hooks 與 status line 先量 | 大 | 003a 至 003e、001、011 | 已完成（`Dialect::{Sh,Bash,Zsh}` 與零設定 `shims/`） |
| 12 | 3 | [010 原生工具的安全](issues/010-native-tool-safety.md) | `panic` 不結束整個 shell；記憶體、Ctrl-C、逾時、錯誤回報清楚 | 中 | 008 | 已完成（`panic = "unwind"` + `catch_unwind` + guard） |
| 13 | 3 | [004 小工具第一組](issues/004-small-tools-group-1.md) | `sleep`、`cp`、`date`、`base64`、`timeout`、`tee`、`shasum` 不再啟動程式 | 中 | 008、010 | 已完成（7 個工具全 in-process） |
| 14 | 3 | [005 xargs 與 awk 子集](issues/005-xargs-and-awk-subset.md) | `xargs` 與常見 `awk` 程式不再啟動程式 | 中 | 004、008、010 | 已完成（`src/awk_xargs.rs` + pipeline fusion + guard，`tests/awk_xargs_parity.rs`） |
| 15 | 3 | [006 jq 子集](issues/006-jq-subset.md) | 常見 `jq` 形式不再啟動程式 | 大 | 008、010 | 已完成（`src/jq.rs` + `gh --jq` 整合、`tests/jq_parity.rs`） |
| 16 | 3 | [007 檔案與系統狀態](issues/007-file-and-system-state-tools.md) | `rm`、`mv`、`chmod`、`diff`、`du`、`df`、`pgrep`；`ps`、`lsof` 先證明 | 中 | 004、008、010 | 已完成（`src/fs_tools.rs` 7 工具 + `ps`/`lsof` 可行性實證、`tests/fs_tools_parity.rs`） |
| 17 | 4 | [012 gh 基礎](issues/012-gh-foundation.md) | HTTPS、登入、JSON 輸出，`--json`、`--jq`、`--template` | 大 | D4、D5、010；`--jq` 依 006 或另決定 | 已完成（`rush --daemon` `dlopen` `libcurl` HTTP/2 連線池 + D5 RAM token 快取） |
| 18 | 4 | [013 gh 讀取命令](issues/013-gh-read-commands.md) | `issue view`、`api`（讀）、`pr view`、`pr checks`、`issue list` 等 | 大 | 012 | 已完成（`api` GET/`--paginate`/read-only GraphQL、`issue`/`pr` `--json` 與 `pr diff`，其餘透明回退） |
| 19 | 5 | [014 git 讀取命令](issues/014-git-read-commands.md) | `rev-parse`、`ls-files`、`ls-tree`、`branch`、`status`、`show`、`diff`、`log`、`grep` | 大 | 008、010 | 已完成（`src/git/read.rs` + `dlopen` `libz.1.dylib`、`tests/git_read_parity.rs`） |
| 20 | 6 | [015 git 寫入與網路](issues/015-git-writes-and-network.md) | `add`、`commit`、`switch`、`checkout`、`worktree`、`fetch`、`push` | 大 | 014、008、010 | 已完成（`src/git/write.rs` + `guard.rs` 寫入防護、`tests/git_write_parity.rs`） |
| 21 | 6 | [016 gh 寫入](issues/016-gh-writes.md) | `pr create`、`issue comment`、`pr merge`、`issue create`、`issue edit`、`issue close`、寫入的 `api` | 大 | 012、013 | 已完成（`rush --daemon` `gh_write` 連線池 + `gh api -X DELETE` 防護、`tests/gh_write_parity.rs`） |
| 22 | 7 | [017 gcloud](issues/017-gcloud.md) | `config get-value`、`config list`，其餘依使用 | 中 | D5、008、010 | 已完成（`src/gcloud.rs` in-process `config` + `rush --daemon` `auth`/`container`/`storage`、`tests/gcloud_parity.rs`） |
| 23 | 7 | [018 glab](issues/018-glab.md) | 14 天無使用，依使用再開始 | 中 | 012、D5 | 已完成（`src/glab.rs` + `rush --daemon` `glab_read`/`glab_write` + guard，`tests/glab_parity.rs`） |
| 24 | 8 | [009 無 fork 的 pipeline](issues/009-pipelines-without-fork.md) | 每個屬於工具的段少一次 fork，約 1 ms | 大 | 004、005、008、010 | 已完成（`try_run_fused_pipe`，16 MiB 上限與 `pipefail` 一致） |
| 25 | 9 | [022 Google CLI](issues/022-google-cli.md) | 五個 P0 共用 daemon 與相容性驗收 | 大（拆分） | 001、010、012、017 | M0 先行提交（`c1603b4`），五項首批已通過本機驗收，M4 與 M5 部分完成 |

### 5.3 階段 9 的決策（2026-12-16）

- 本機差分驗收涵蓋五個 CLI 共 473 種形式，兩種語系的 946 組原版對照與 9,460 次 shell 路由檢查皆相符。另外驗證 307 組 API 錯誤與空清單、4 組 SDK 限流，未重複計入指令覆蓋。`9705daa` 的 [460 筆同版量測](benchmarks/google-cli-022-release.csv) 和雙語系檢查共 10,146 對相符。見 [022k](issues/022k-verification.md) 與[逐項效能紀錄](../BENCHMARKS.md#google-cli-022)。尚未移除回退或更動使用者的 agent 設定。

- P0 固定為 `gws`、`gcloud`、`gsutil`、`kubectl`、`kustomize`。其餘 CLI 依 [022l](issues/022l-ecosystem.md) 延後。保留 017 成果、原語法、已登入的身分與必要回退。
- 先完成 M0 文件，M1 量測，M2 共用基礎，再同步推進 M3 五項首批讀取與渲染。M4 登入與管線、M5 串流與進階讀取、M6 經逐項驗證的寫入、M7 其他生態。各階段出口見 [022 矩陣](issues/022-google-cli.md)。
- 沿用 D4、D5 及唯一相依 `libc`。移植 faberline/core 的適用邏輯、測試與授權。分開量測外部取證、完整外部執行和完全原生，逐項更新 [子議題](issues/README.md) 與效能證據。

為什麼是這個順序：

- **結果先於速度**：階段 1 先讓結果相同。011 也修正 bash 呼叫用 zsh 規則的錯誤結果；這不能等到之後。
- **試行不必等 003**：回退到 zsh 讓 008 步驟 1 是安全的。它的 trace 給出各種回退原因的次數，003a 至 003e 與 019 用它排順序。所以 008 依賴 001、002、011，而不是 003。
- **zsh 與試行先於大型程式**：agent 在用到 rush 之前不會得到加速。所以 zsh 的回退與試行（階段 2）排在 `gh` 與 `git` 之前。
- **離開 zsh 最有價值**：每個呼叫省下約 10–25 ms（見第 3.5 節）。一個外部程式約 1–2 ms，pipeline 中每個工具段一次 fork 約 1 ms。
- **`gh` 先於 `git`**：`gh` 每次啟動約 54 ms CPU，`git` 約 8 ms；每次呼叫省下的 CPU 較多。`gh` 的 HTTPS 與登入（D4、D5）是第一個需要決定的基礎。
- **寫入在讀取之後**：寫入出錯可能遺失工作或改變公開資料，所以先把讀取做穩（階段 4 與 5），寫入（階段 6）才有測試與決定做依據。
- **011 在 008 之前**：agent 模式目前有與 zsh 不同的結果，其中 glob 沒有符合時會停止整條命令，這個最嚴重。在它修好之前，agent 不能使用 rush，所以 008 依賴 011。
- **010 排在小工具之前**：in-process 的工具只要 panic 就結束整個 shell（`panic = "abort"`）。004 之後的工具會在 shell process 內執行更多工作，所以先處理 010。

## 6. 不是目標

- 改寫 script 語言（`python3`、`perl`、`node`、`ruby` 等）與建置程式（`cargo`、`uv`、`docker` 等）。rush 直接啟動它們。
- 互動模式的外部程式（規則 7）。

舊版的「改寫 `git`、`gh`、`cargo`、`python3`、`uv`、`docker`」與「結果無法證明相同的形式不接手」已取代：`git` 與 `gh` 是 100% 替換的對象（第 0 節）；結果無法證明相同的形式是回退，不是非目標（規則 9）。

## 7. 待使用者決定

**D1：多個檔案與遞迴 `grep` 的輸出順序。已決定（2026-12-13）。**
- rush 使用固定的順序：檔案參數依給定的順序；資料夾依深度優先，同一層的名稱依 bytes 排序（不使用 locale）。
- 理由：另一個選項（把這類呼叫交給 zsh）會把搜尋留在 zsh，使用者不要這樣做。
- 量測（2026-12-13）：用 zsh 執行 `grep -rn`、`grep -rln`、`grep -n` 對多個檔案，30 次執行出現 30 種不同的檔案順序。排序後的行相同；加上 `| head -5` 後，連內容都會不同。所以 rush 的固定順序不必符合 zsh 的順序，比對時要先依檔案排序。
- 分支 `claude/grep-many-files-990d5a` 的選項 B 實作不採用（見 [002](issues/002-grep-many-files.md)）。

**D2：議題的存放位置（未決定）。**
- repo 目前沒有 git remote，所以議題先是檔案。
- 選項：建立私有的 `faberline/rush` repo，把議題移到 GitHub issues。

**D3：何時對所有 agent 開啟 `CLAUDE_CODE_SHELL_PREFIX`（未決定）。**
- 在 011 完成、008 試行之後決定。目前這個 session 的環境沒有設定這個變數（只確認了這個 session；使用者的設定檔沒有檢查），所以 agent 目前還沒有使用 rush。

**D4：rush 如何發出 HTTPS 請求。已決定並實作（2026-12-14）。**
- 採用選項 A 的動態載入版本：不新增任何 Rust crate（仍僅依賴 `libc = "0.2"`）；一般 `rush` 二進位檔**不連結** `libcurl`（`otool -L` 僅見 `/usr/lib/libSystem.B.dylib`，二進位大小 1.3M，冷啟動零額外負擔）。
- 僅在常駐的 `rush --daemon` 內透過 `dlopen("/usr/lib/libcurl.4.dylib", RTLD_LAZY)` 載入系統 `libcurl`，並以 `curl_multi` + `CURL_HTTP_VERSION_2TLS` + `CURLPIPE_MULTIPLEX` 維持 HTTP/2 TLS 連線池，沿用系統憑證與代理設定。

**D5：rush 如何讀取 `gh`、`glab`、`gcloud` 的登入。已決定並實作（2026-12-14，`gh`）。**
- 優先使用呼叫端環境變數 `GH_TOKEN` / `GITHUB_TOKEN`；未提供時於 `rush --daemon` 內執行一次 `gh auth token --hostname <host>` 並僅快取於 daemon RAM 中。
- 嚴格遵守規則 10：token 絕不寫入磁碟（`stats.json`、`debug-*.log`）、trace 或錯誤訊息（並套用 `TOKEN=`、`Bearer `、`ghp_`、`github_pat_`、`glpat-`、`ya29.` 遮罩）。
- `gcloud auth print-access-token` 已由 [017](issues/017-gcloud.md) 實作。僅在使用者明確執行時輸出 token，其他讀取由 [022h](issues/022h-credentials.md) 的 RAM 快取與 SDK 取證處理。

**其他待確認（未編號）**
- 證明不了相同的形式（例如 `ps` 與 `lsof`，`ps` 是 setuid root，權限範圍可能與 rush 內不同）：最後保留回退，還是不接手？100% 的定義要求每個形式都被證明或移除回退，所以這要由使用者決定。
- 寫入命令的 guard 規則（見規則 5）：要擴充哪些 guard 規則，由 015 與 016 的決定帶出。
- 測試用的 GitHub 帳號與一次性 repo（016 的測試）：由使用者提供或決定。

## 8. 索引

- [022 Google CLI 與 022a–l](issues/022-google-cli.md)

- 常駐服務與雙傳輸架構（Frozen Contract v1.1）：[daemon.md](daemon.md)
- 議題索引：[issues/README.md](issues/README.md)
- 議題檔：[001](issues/001-measure-coverage-by-form.md)、[002](issues/002-grep-many-files.md)、[003](issues/003-fewer-zsh-fallbacks.md)（總表）、[003a](issues/003a-zsh-syntax.md)、[003b](issues/003b-command-name-from-variable.md)、[003c](issues/003c-snapshot-functions-and-aliases.md)、[003d](issues/003d-zsh-builtins.md)、[003e](issues/003e-last-pipeline-command.md)、[019](issues/019-bash-and-sh.md)、[004](issues/004-small-tools-group-1.md)、[005](issues/005-xargs-and-awk-subset.md)、[006](issues/006-jq-subset.md)、[007](issues/007-file-and-system-state-tools.md)、[008](issues/008-trial-and-rollout.md)、[009](issues/009-pipelines-without-fork.md)、[010](issues/010-native-tool-safety.md)、[011](issues/011-agent-mode-differs-from-zsh.md)、[012](issues/012-gh-foundation.md)、[013](issues/013-gh-read-commands.md)、[014](issues/014-git-read-commands.md)、[015](issues/015-git-writes-and-network.md)、[016](issues/016-gh-writes.md)、[017](issues/017-gcloud.md)、[018](issues/018-glab.md)
