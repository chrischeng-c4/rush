# Rush 路線圖 · 先讓 agent 的管線留在 Rush

**產品優先順序（2026-12-16）**　Agent 執行是 P0，人類 REPL 是 P1。新工作依[效能與互動設計原則](performance.md)評估。第 3 節保留原始量測，第 5 節保留各階段的依賴與排程紀錄。

**2026-12-16 更新**　階段 9 優先實作 [022 Google 生態系](issues/022-google-cli.md)。舊數據保留原量測日期，歷史的零覆蓋率不代表目前支援狀態。

**2026-12-20 更新**　維護者決定 `gh` 與 `glab` 100% 由 rush 原生支援，沒有安裝原版也能使用。見 [026](issues/026-gh-glab-native.md) 與 [#122](https://github.com/chrischeng-c4/rush/issues/122)。

資料來源為 [README.md](../README.md)、[BENCHMARKS.md](../BENCHMARKS.md)（2026-12-12）與 `rush:console` 的匿名統計（2026-12-13）。推算值標為「粗估」，沒有量到的項目標為「未量測」。

## 0. 目標（2026-12-16）

**先做到 agent 的命令不必退回 zsh、bash 或 sh。** Rush 處理 shell 語意與管線，外部程式可以直接執行。只要相容性與 guard 允許，單一工具超出內建範圍時只交出那一段。使用者明確指定的 shell 與腳本解譯器仍須保留原本語意。

1. **先支援組合。** 優先讓 `find`、`grep`、glob、`xargs` 和 `jq` 能和其他命令串接。測真正常用的整條管線，包含特殊檔名、引用、錯誤、空輸入和提前結束。見[管線驗收與量測](issues/021-agent-pipelines.md)。
2. **大型工具可以直接執行。** `git`、`gh` 等已有的內建子集繼續使用。其餘形式如 `git rm` 可直接執行原生 CLI。是否擴大子集取決於每次 CPU 差值、使用量、工程量和維護風險。保留直接執行可以是長期選擇。例外是維護者指定完整原生支援的 `gws`（[024](issues/024-gws-native.md)）、`gh` 與 `glab`（2026-12-20，[026](issues/026-gh-glab-native.md)）、`git`（2026-12-23，分階段，[028](issues/028-git-native.md)），以及 `gcloud`（2027-01-01，分階段，[040](issues/040-gcloud-native.md)）：目標是不安裝原版也能使用。
3. **保留必要的相容路徑。** 若 Rush 無法保留方言、函式、alias 或 login 初始化，依 guard 決定是否在執行前交回相應 shell。移除既有回退仍需 trace 顯示 **14 天**沒有使用且使用者同意。受保護的刪除遵守第 4 節規則 5。
4. **合併同一筆呼叫的相容段落。** 優先整條合併，遇到外部工具保留必要的 pipe。相容的前段和尾段仍可分別合併。見 [023](issues/023-partial-pipeline-fusion.md)。

2026-12-13 的排程以全面內建為方向。現在先解決 shell 回退，外部工具的內建率用於選擇後續優化項目。

### 設計原則：開箱即用（2026-12-13，使用者決定）

rush 開箱即用：需要的設定越少越好，agent 不需要知道 rush 的存在也能使用它。

1. **agent 寫出的命令與以前相同。** agent 不需要知道 rush 會執行它：沒有新語法、沒有特殊旗標，prompt 或 skill 文字裡不提 rush。
2. **agent 模式不需要設定檔。** 預設值必須正確。rush 自己找到需要的東西：snapshot、`PATH`，以及 `git`、`gh` 既有的設定與登入。不要求使用者提供第二份。
3. **新的設定需要理由。** 只有在正確的預設值不可能時，才新增設定。現有的環境變數 `RUSH_EXTERNAL`、`RUSH_AGENT_TRACE`、`RUSH_TOOL_STRICT` 只供測試與找錯用，不是一般使用。
4. **rush 無法執行時，自己改用原來的程式**，輸出與訊息和 agent 今天會看到的相同。agent 不需要選擇，也不需要重試。
5. **開啟與關閉 Claude Code 的 rush 各是一步。** 今天要設 `CLAUDE_CODE_SHELL_PREFIX` 與名為 `rush-agent` 的連結（或 `--agent-prefix`）。目標是一個命令開啟、一個命令關閉，會先顯示變更，只在使用者執行時才改設定檔。見 [008](issues/008-trial-and-rollout.md)。
6. **Claude Code 更新後保留相容性。** Rush 以已驗證的函式定義與版本表判斷是否接手。未知版本保留回退，驗證方式見 [003c](issues/003c-snapshot-functions-and-aliases.md)。

每個議題的驗收條件都有一條：「不需要任何設定，且 agent 寫的命令不因此改變。」

## 1. 目標與理由

### P0 · Agent 執行

同一台主機上有許多 agent 並行。每次啟動 shell、載入 snapshot 或建立子程序的成本都會累積。依以下順序評估改動。

1. **結果與安全性。** 依目標 shell 或工具比對 stdout、stderr、結束狀態與副作用，涵蓋 C 和 en_US.UTF-8。保留 guard 及必要的回退。
2. **先減少 shell 回退。** 優先修正讓整段命令交回 shell 的呼叫包裝、函式或語法。讓既有內建工具與外部程式能一起工作。
3. **每次呼叫與整機的 CPU time。** 用 M1 和 M2 找出高頻形式，另量 CPU、吞吐量與等待時間，再衡量開發與維護成本。

指令的狀態、控制流程和副作用優先於效能。錯誤文字預設相容，另以 [022](issues/022-agent-diagnostics.md) 比較 Rush 自身的錯誤格式是否有助於 agent 修正命令。

2026-12-12 的 agent path 量測中，`true` 經 zsh + snapshot 約用 12.9–16.6 ms CPU，經 rush 約用 2.3 ms。其他命令的差額依各自的執行路徑量測。

### P1 · 人類 REPL

人類操作頻率與併發量低，以好用為主。提示列、配色、行內建議、補全和歷史搜尋可按需使用 CPU。優先處理影響輸入、閱讀、取消和修正指令的問題。共用同一套執行核心，將介面初始化、資料查詢與重畫留在 REPL，讓 agent 路徑不負擔這些工作。

## 2. 怎麼量

效能工作按**同一期間受影響的呼叫次數 × 每次平均節省的 CPU time**排序，扣除其他路徑新增的成本。主機有多少核心會影響完成時間，累積 CPU 秒仍逐次加總。量測時分開記錄 CPU time、wall time 與吞吐量，方法見[量測與驗收](performance.md)。

M1 是當前的路由目標。M2 用來找值得內建的形式。以下按 agent 請求或命令形式評估，daemon 的 `rush stats` 裡，M1、M2 按 Rush 啟動次數計算，`requests` 按工具請求計算，見[一次請求的紀錄](daemon.md#records-of-one-tool-request)。

**M1 · 整條 agent 請求無須回退到 zsh、bash 或 sh 的比例。目標 100%，99% 是原試行里程碑。**
- 2026-12-13 的歷史估計為 **≥ 58.3%**（6,000 筆 Bash call，只做路由、不執行，只算 zsh 路線）。測試資料夾裡缺的檔案被算成「未接手」。bash 與 sh 的路線當時未量測（見 019）。
- 由 rush 直接啟動的程式（`git`、`gh`、`cargo`、`python3` 等）不經 zsh，所以算在 M1 內。

**M2 · 指定工具按命令形式計算的內建率。直接執行外部工具也能達到 M1，無須先達成特定 M2。**
- 分母不含 script 語言與建置程式（見第 0 節）。
- 2026-12-13 的 shell 語法與小工具按名稱計算為 **94.6%**。當時 `git`、`gh`、`glab`、`gcloud` 尚未內建。後續已有部分形式由 Rush 或 daemon 處理，見第 5 節。
- 原階段 3 以小工具內建率 99% 估算工作量。以下是 2026-12-13 按名稱的估計。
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
5. **guard 必須仍能看到會刪除、覆寫或改變公開資料的命令**。維護者於 2026-12-31 決定移除垃圾桶規則（[#330](https://github.com/chrischeng-c4/rush/issues/330)）：`rm`、`rmdir`、`unlink` 與 zsh 一樣直接刪除，不再移到垃圾桶（理由：不釋放空間且造成困擾；代價：刪錯救不回來）。家目錄本身、Git 專案根目錄、包含家目錄或 Git 專案根目錄的資料夾（如 `~/Repos`；維護者 2027-01-01 決定，目前工作區內含其他 Git 根目錄的子資料夾維持放行，代價是工作區內未推送的獨立 clone 會直接刪除，見 [039](issues/039-guard-delete-contains-protected.md)）、系統路徑、`.` 與 `..`、`~/.Trash` 內容等受保護目標仍一律拒絕，交給其他 shell 且目標執行時才知道的刪除仍拒絕。已知缺口與驗證進度見 [020](issues/020-claude-prefix-fallbacks.md)，其餘限制見 [guard 實作](../src/guard.rs)與[測試](../tests/agent_guard.rs)。
6. **不新增 crate，除非使用者決定**（見 D4）。2026-12-20 決定：`gh secret set` 可加入 `crypto_box`（加入前確認審查狀態、授權和執行檔大小）；`gh`／`glab` 的其他相依研究後再決定，見 [026](issues/026-gh-glab-native.md#11-決定與待決定事項)。
7. **互動模式保留工作控制。** 互動執行外部工具時，保留前景程序群組與 Ctrl-C、Ctrl-Z 的行為。`cd` 等改變 shell 狀態的 builtin 仍由 shell 自己執行。
8. **agent 模式與目標 shell 的結果必須相同**。[011](issues/011-agent-mode-differs-from-zsh.md) 已處理 glob、排序與 BOM 等已知差異。Claude Code 的呼叫格式更新後，分別驗證外層 login shell 和內層 prefix，見 [020](issues/020-claude-prefix-fallbacks.md)。
9. **分清楚直接執行與 shell 回退。** 工具的選項或格式超出內建範圍時，優先直接執行該工具。若 shell 語意無法保證，依第 0 節保留必要回退。不得因管線某一段失敗就重跑整條命令。
10. **認證（D5 決定前）**：`gh`、`glab`、`gcloud` 只使用既有的登入；不印出、不儲存 token，也不寫入 trace。2026-12-20 起 `gh`、`glab` 例外：完整原生支援包含登入，rush 依原版的規則讀寫共用的設定與 keychain，只在使用者明確要求時印出 token（[026](issues/026-gh-glab-native.md#4-登入與憑證)）。2027-01-01 起 `gcloud` 同樣例外：登入、更新、撤銷時讀寫原版的憑證檔，只在使用者執行輸出 token 的指令時印出（[040](issues/040-gcloud-native.md#4-設定與登入)）。
11. **寫入命令**（`git` 寫入與網路、`gh` 寫入、`gcloud` 寫入）：每個命令各自有對一次性 repo 的測試，並有使用者對該命令的決定，才在 rush 內執行。會遺失工作或改變公開資料的命令，測試最嚴格，且 guard 必須看得到。`gh`、`glab` 例外：維護者 2026-12-20 的整批決定取代逐命令決定，測試只用本機假伺服器，不寫真實的 repo（[026](issues/026-gh-glab-native.md#5-寫入規則)、[#122](https://github.com/chrischeng-c4/rush/issues/122)）。`gcloud` 階段 1 的設定與登入指令屬於 2027-01-01 的決定，範圍列在 [040](issues/040-gcloud-native.md#7-寫入)；雲端資源的寫入仍適用本規則。
12. **script 語言與建置程式不改寫**：rush 直接啟動 `python3`、`perl`、`node`、`cargo`、`uv`、`docker` 等。

## 5. 階段與順序

### 5.1 原始階段（2026-12-13）與階段 9（2026-12-16）

下表保留原排程與當時的出口條件。新工作依第 0 節決定是否值得內建。階段 3 至 5 的內建率不再是發行或支援某個工具的必要條件。`gh` 與 `glab` 自 2026-12-20 起依 [026](issues/026-gh-glab-native.md) 與 [#122](https://github.com/chrischeng-c4/rush/issues/122) 的順序進行，取代下表階段 4、6、7 中它們的範圍。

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

下表記錄 `rush:console` 當時排定的順序。後續工作先看正確性、安全性和依賴，再用第 2 節的方法比較同一階段各項改動能省下的整機 CPU 秒。

| 順序 | 階段 | 議題 | 效果 | 大小 | 依賴 | 狀態 |
|---:|:---:|---|---|---|---|---|
| 1 | 1 | [001 依形式量測覆蓋率](issues/001-measure-coverage-by-form.md) | 量出 M2 的真實數字；不改執行結果 | 小 | — | 已有分類器、`--agent-coverage` 與 `rush stats`，離線彙整待核對 |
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
| 17 | 4 | [012 gh 基礎](issues/012-gh-foundation.md) | HTTPS、登入、JSON 輸出，`--json`、`--jq`、`--template` | 大 | D4、D5、010；`--jq` 依 006 或另決定 | 基礎已完成，完整範圍見 [026](issues/026-gh-glab-native.md)（`rush --daemon` `dlopen` `libcurl` HTTP/2 連線池 + D5 RAM token 快取） |
| 18 | 4 | [013 gh 讀取命令](issues/013-gh-read-commands.md) | `issue view`、`api`（讀）、`pr view`、`pr checks`、`issue list` 等 | 大 | 012 | 部分形式已完成（`api` GET/`--paginate`/read-only GraphQL、`issue`/`pr` `--json` 與 `pr diff`，其餘透明回退） |
| 19 | 5 | [014 git 讀取命令](issues/014-git-read-commands.md) | `rev-parse`、`ls-files`、`ls-tree`、`branch`、`status`、`show`、`diff`、`log`、`grep` | 大 | 008、010 | 已完成（`src/git/read.rs` + `dlopen` `libz.1.dylib`、`tests/git_read_parity.rs`） |
| 20 | 6 | [015 git 寫入與網路](issues/015-git-writes-and-network.md) | `add`、`commit`、`switch`、`checkout`、`worktree`、`fetch`、`push` | 大 | 014、008、010 | 已完成；`switch`、`checkout`、`worktree remove`、`commit`、`fetch` 暫時交給官方 git（#194）（`src/git/write.rs` + `guard.rs` 寫入防護、`tests/git_write_parity.rs`） |
| 21 | 6 | [016 gh 寫入](issues/016-gh-writes.md) | `pr create`、`issue comment`、`pr merge`、`issue create`、`issue edit`、`issue close`、寫入的 `api` | 大 | 012、013 | 部分形式已完成（`rush --daemon` `gh_write` 連線池 + `gh api -X DELETE` 防護、`tests/gh_write_parity.rs`） |
| 22 | 7 | [017 gcloud](issues/017-gcloud.md) | `config get-value`、`config list`，其餘依使用 | 中 | D5、008、010 | 已完成（`src/gcloud.rs` in-process `config` + `rush --daemon` `auth`/`container`/`storage`、`tests/gcloud_parity.rs`） |
| 23 | 7 | [018 glab](issues/018-glab.md) | 部分形式原生；全部指令在 [026](issues/026-gh-glab-native.md) 的範圍 | 中 | 012、D5 | 部分形式已完成（`src/glab.rs` + `rush --daemon` `glab_read`/`glab_write` + guard，`tests/glab_parity.rs`） |
| 24 | 8 | [009 無 fork 的 pipeline](issues/009-pipelines-without-fork.md) | 每個屬於工具的段少一次 fork，約 1 ms | 大 | 004、005、008、010 | 原始版本已完成。局部合併與實測見 [023](issues/023-partial-pipeline-fusion.md) |
| 25 | 9 | [022 Google CLI](issues/022-google-cli.md) | 五個 P0 共用 daemon 與相容性驗收 | 大（拆分） | 001、010、012、017 | M0 先行提交（`3cfad15`），五項首批已通過本機驗收，M4 與 M5 部分完成 |

### 5.3 階段 9 的決策（2026-12-16）

- 本機差分驗收涵蓋五個 CLI 共 473 種形式，兩種語系的 946 組原版對照與 9,460 次 shell 路由檢查皆相符。另外驗證 307 組 API 錯誤與空清單、4 組 SDK 限流，未重複計入指令覆蓋。`cc7886a` 的 [460 筆同版量測](benchmarks/google-cli-022-release.csv) 和雙語系檢查共 10,146 對相符。見 [022k](issues/022k-verification.md) 與[逐項效能紀錄](../BENCHMARKS.md#google-cli-022)。尚未移除回退或更動使用者的 agent 設定。

- P0 固定為 `gws`、`gcloud`、`gsutil`、`kubectl`、`kustomize`。其餘 CLI 依 [022l](issues/022l-ecosystem.md) 延後。保留 017 成果、原語法、已登入的身分與必要回退。
- 先完成 M0 文件，M1 量測，M2 共用基礎，再同步推進 M3 五項首批讀取與渲染。M4 登入與管線、M5 串流與進階讀取、M6 經逐項驗證的寫入、M7 其他生態。各階段出口見 [022 矩陣](issues/022-google-cli.md)。
- 2026-12-17 使用者決定 `gws` 完整原生支援，含登入與寫入，不需安裝原版。見 [024](issues/024-gws-native.md)。2026-12-18 決定：`gws` 的憑證加密可加入經審查的 Rust crate，其他部分仍只相依 `libc`。
- 2027-01-01 維護者同意把內建 CLI 各自拆成一個 crate，留在同一個 repo，不新增外部相依。設計與步驟見 [041](issues/041-cli-crates.md)。
- 沿用 D4、D5；相依除 `libc` 外是 `gws` 的加密 crate，以及 2026-12-20 同意的 `crypto_box`（只用於 `gh secret set`，尚未加入）。移植 faberline/core 的適用邏輯、測試與授權。分開量測外部取證、完整外部執行和完全原生，逐項更新 [子議題](issues/README.md) 與效能證據。

原始排程的理由如下，數字沿用當時的量測。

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
- 在互動模式下，為提高 agent 覆蓋率而把外部工具搬進 shell 程序。REPL 的操作體驗仍是產品目標，見第 1 節和規則 7。

- 為了內建率重寫整個 `jq` 或其他大型 CLI。以特定參數和組合的實際收益決定投入。例外是使用者指定的 `gws`（[024](issues/024-gws-native.md)）、`gh` 與 `glab`（2026-12-20 決定：要在沒有原版的機器上使用，[026](issues/026-gh-glab-native.md)）、`git`（2026-12-23 決定，理由相同，[028](issues/028-git-native.md)），以及 `gcloud`（2027-01-01 決定，理由相同，[040](issues/040-gcloud-native.md)）。

## 7. 待使用者決定

**D1：多個檔案與遞迴 `grep` 的輸出順序。已決定（2026-12-13）。**
- rush 使用固定的順序：檔案參數依給定的順序；資料夾依深度優先，同一層的名稱依 bytes 排序（不使用 locale）。
- 理由：另一個選項（把這類呼叫交給 zsh）會把搜尋留在 zsh，使用者不要這樣做。
- 量測（2026-12-13）：用 zsh 執行 `grep -rn`、`grep -rln`、`grep -n` 對多個檔案，30 次執行出現 30 種不同的檔案順序。排序後的行相同；加上 `| head -5` 後，連內容都會不同。所以 rush 的固定順序不必符合 zsh 的順序，比對時要先依檔案排序。
- 分支 `claude/grep-many-files-990d5a` 的選項 B 實作不採用（見 [002](issues/002-grep-many-files.md)）。

**D2：議題的存放位置。已決定（2026-12-19）。**
- 決定：工作項目、驗收條件和進度以 GitHub issues 為準。每次迭代有自己的 epic，整體先後次序見 [#4](https://github.com/chrischeng-c4/rush/issues/4)，錯誤修正歸到 [epic #101](https://github.com/chrischeng-c4/rush/issues/101)。[docs/issues/](issues/README.md) 的檔案留在原位，作為規格、設計和歷史紀錄；它們不再是工作項目的正本。不搬移、不改名、不刪除，也不逐一開成 issue。
- 理由：同一項工作只能有一個正本。接手的 agent 只能從 GitHub 看到進度，所以進度要留在 GitHub。
- 相關議題：[#106](https://github.com/chrischeng-c4/rush/issues/106)。[#4](https://github.com/chrischeng-c4/rush/issues/4) 記錄工作順序與合併進度。文件與 GitHub 編號各自獨立。

**D3：何時對所有 agent 開啟 `CLAUDE_CODE_SHELL_PREFIX`（未決定）。**
- 011 已完成，008 已提供[試行與回復流程](trial-and-rollout.md)。[Hangar 的取樣](issues/020-claude-prefix-fallbacks.md)確認部分 Claude Code 呼叫已經過 Rush。全面啟用仍由使用者決定。

**D4：rush 如何發出 HTTPS 請求。已決定並實作（2026-12-14）。**
- 採用選項 A 的動態載入版本：不新增任何 Rust crate（仍僅依賴 `libc = "0.2"`）；一般 `rush` 二進位檔**不連結** `libcurl`（`otool -L` 僅見 `/usr/lib/libSystem.B.dylib`，二進位大小 1.3M，冷啟動零額外負擔）。
- 僅在常駐的 `rush --daemon` 內透過 `dlopen("/usr/lib/libcurl.4.dylib", RTLD_LAZY)` 載入系統 `libcurl`，並以 `curl_multi` + `CURL_HTTP_VERSION_2TLS` + `CURLPIPE_MULTIPLEX` 維持 HTTP/2 TLS 連線池，沿用系統憑證與代理設定。
- 調整：原生 `gws`（[024](issues/024-gws-native.md#架構)）以及 `gh`、`glab`（2026-12-20，[026](issues/026-gh-glab-native.md#34-daemon-與用戶端行程)）在登入、上傳下載、長時間命令或 daemon 不可用時，也在用戶端行程 `dlopen` 系統 `libcurl`。「僅依賴 `libc`」之後已有例外：macOS 上的 `ring`（2026-12-18，`gws`）。

**D5：rush 如何讀取 `gh`、`glab`、`gcloud` 的登入。已決定並實作（2026-12-14，`gh`）。**
- 依照 gh 的規則選 token：github.com 用呼叫端的 `GH_TOKEN` / `GITHUB_TOKEN`，其他主機只用 `GH_ENTERPRISE_TOKEN` / `GITHUB_ENTERPRISE_TOKEN`。沒有環境 token 時，`rush --daemon` 以呼叫端的 gh 設定目錄執行 `gh auth token --hostname <host>`，token 只快取於 daemon RAM，最多 10 分鐘、32 筆，`hosts.yml` 改變即失效。細節見 [daemon](daemon.md)。
- 嚴格遵守規則 10：token 絕不寫入磁碟（`stats.json`、`debug-*.log`）、trace 或錯誤訊息（並套用 `TOKEN=`、`Bearer `、`ghp_`、`github_pat_`、`glpat-`、`ya29.` 遮罩）。
- 例外（2026-12-20）：上述 daemon 快取仍只在記憶體。原生 `gh`、`glab` 在登入、登出、切換與 OAuth 更新時，寫入與原版共用的憑證位置（設定檔或 keychain），見 [026](issues/026-gh-glab-native.md#42-更新)。
- 例外（2027-01-01）：原生 `gcloud` 在登入、切換、撤銷與 token 更新時，寫入與原版共用的 `credentials.db`、`access_tokens.db` 和 ADC 檔案，見 [040](issues/040-gcloud-native.md#4-設定與登入)。記錄、trace、統計與錯誤訊息仍一律不得含 token。
- `gcloud auth print-access-token` 已由 [017](issues/017-gcloud.md) 實作。僅在使用者明確執行時輸出 token，其他讀取由 [022h](issues/022h-credentials.md) 的 RAM 快取與 SDK 取證處理。

**其他待確認（未編號）**
- 寫入命令的 guard 規則（見規則 5）：要擴充哪些 guard 規則，由 015 與 016 的決定帶出。
- 測試用的 GitHub 帳號與一次性 repo（016 的測試）：由使用者提供或決定。

## 8. 索引

- [021 搜尋、檔名和 JSON 管線](issues/021-agent-pipelines.md)
- [022 Agent 錯誤格式實驗](issues/022-agent-diagnostics.md)
- [023 整條與局部管線合併](issues/023-partial-pipeline-fusion.md)
- [024 gws 原生支援（含登入）](issues/024-gws-native.md)
- [025 文件類 CLI：CSV 與 XLSX 讀取](issues/025-document-clis.md)
- [026 gh 與 glab 完整原生支援](issues/026-gh-glab-native.md)

- [效能與互動設計原則](performance.md)
- [020 Claude Code 外層與內層回退的重現及 CPU 對照](issues/020-claude-prefix-fallbacks.md)
- [022 Google CLI 與 022a–l](issues/022-google-cli.md)

- 常駐服務與雙傳輸架構（Frozen Contract v1.1）：[daemon.md](daemon.md)
- 議題索引：[issues/README.md](issues/README.md)
- 議題檔：[001](issues/001-measure-coverage-by-form.md)、[002](issues/002-grep-many-files.md)、[003](issues/003-fewer-zsh-fallbacks.md)（總表）、[003a](issues/003a-zsh-syntax.md)、[003b](issues/003b-command-name-from-variable.md)、[003c](issues/003c-snapshot-functions-and-aliases.md)、[003d](issues/003d-zsh-builtins.md)、[003e](issues/003e-last-pipeline-command.md)、[019](issues/019-bash-and-sh.md)、[004](issues/004-small-tools-group-1.md)、[005](issues/005-xargs-and-awk-subset.md)、[006](issues/006-jq-subset.md)、[007](issues/007-file-and-system-state-tools.md)、[008](issues/008-trial-and-rollout.md)、[009](issues/009-pipelines-without-fork.md)、[010](issues/010-native-tool-safety.md)、[011](issues/011-agent-mode-differs-from-zsh.md)、[012](issues/012-gh-foundation.md)、[013](issues/013-gh-read-commands.md)、[014](issues/014-git-read-commands.md)、[015](issues/015-git-writes-and-network.md)、[016](issues/016-gh-writes.md)、[017](issues/017-gcloud.md)、[018](issues/018-glab.md)、[027](issues/027-lighthouse-native.md)、[028](issues/028-git-native.md)
