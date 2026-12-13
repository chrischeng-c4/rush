# rush 路線圖：agent 的命令列工作在 rush 內原生完成

狀態日期：2026-12-13。來源：`rush:console` 的量測（只有總數，沒有指令文字），以及 repo 內的 [README.md](../README.md) 與 [BENCHMARKS.md](../BENCHMARKS.md)。標示「2026-12-12」的數字來自 BENCHMARKS.md；標示「2026-12-13」的數字來自 rush:console。沒有量到的寫「未量測」。

## 1. 目標與理由

使用者在同一台機器上同時跑數百個 agent。agent 的命令應該：

1. **結果相同**：stdout、stderr、結束狀態與原本的程式一致（C 與 en_US.UTF-8 locale 都要一致）。
2. **總 CPU 較少**：每個命令省下啟動 zsh 與載入 snapshot 的成本。
3. **覆蓋率較高**：更多命令在 rush 內執行，而不是交給 zsh 或外部程式。

三者的順序不能換。結果不同的加速不算完成。

每次 Bash tool call 經 zsh 執行時，依 2026-12-12 的 agent path 量測，CPU 約 12.9–16.6 ms（`true`，zsh + snapshot）；由 rush 執行同一個指令約 2.3 ms。換句話說，每個留在 zsh 的呼叫多花約 10–14 ms CPU。數百個 agent 同時執行時，這個數字會累積起來。

## 2. 「99%」怎麼量

有兩個數字（M1、M2），另有一個範圍外的群組。

**M1：Bash call 不啟動 zsh 的比例。目標 ≥ 99%。**
- 現況：**≥ 58.3%**（2026-12-13，6,000 筆 Bash call，只做路由、不執行）。這是下限：測試資料夾裡缺的檔案被算成「未接手」。
- 範圍外的大型程式（見下）算在 M1 內，因為 rush 直接啟動它們，不經 zsh。

**M2：屬於「shell 語法或小工具」的命令，在 rush 內執行的比例。目標 ≥ 99%。**
- 現況：**94.6%**（2026-12-13，只按命令名稱計算）。
- 按形式（實際使用的參數）計算的比例**尚未量測**，一定更低。[議題 001](issues/001-measure-coverage-by-form.md) 會量這個數字。
- 依 rush:console 的計算（2026-12-13），以下是按名稱的覆蓋率對各個小工具組合的結果：
  - 第 3 節列出的前 14 個小工具全部加入：**99.04%**。其中 `ps` 與 `perl` 不在本計畫內。
  - 不含 `ps` 與 `perl`：約 **98.7%**。
  - 再加上 `shasum`、`df`、`mv`、`chmod`、`tee`：約 **99.06%**。
- 所以 004 至 007 合起來，按名稱才剛好達到 99%。這只是按名稱的數字；按形式仍要由 001 量。

**範圍外：大型程式。**
- `git`、`gh`、`cargo`、`python3`、`uv`、`docker` 等，占全部命令的 27%。這個「其他」群組也含專案 script，以及計數腳本誤讀的一些字詞。
- rush 直接啟動它們，不經 zsh，所以在 M1 中算數。
- rush **不改寫**它們。

## 3. 資料

來源：2026-12-13 的 rush:console 量測。期間 14 天，截至 2026-12-13；85,976 筆 Bash call，408,291 個命令。只有總數，沒有指令文字。

**全部命令的分類**

| 類別 | 占比 |
|---|---:|
| rush 有的工具（in-process 或 rush 內建） | 50.0% |
| rush 有的 shell builtin | 19.1% |
| rush 沒有的小工具 | 3.9% |
| 其他（大型程式、專案 script、誤讀的字詞） | 27.0% |

**rush 沒有的小工具（次數，2026-12-13）**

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

**常見的前端命令**：`grep` 出現在 45% 的 call；`git` 20%；`gh` 19%；`python3` 14%；`cargo` 10%。

**pipeline**：51,335 個 call 含 pipeline。其中 45.5% 的 pipeline 每一段 rush 都有；94.9% 的 pipeline 除第一段外每一段 rush 都有。

**每個 call 的 CPU（ms，中位數，zsh 與 rush，2026-12-13）**

| 命令 | zsh | rush |
|---|---:|---:|
| `true` | 14.4 | 3.0 |
| `grep file \| head` | 29.3 | 4.4 |
| `grep \| cut \| head` | 31.7 | 5.2 |
| `cat \| grep \| sort \| uniq` | 31.2 | 5.5 |
| `git log \| head` | 22.7 | 10.2 |

量測時 load average 約 14–22，機器有 10 個核心。

同一類數字在 repo 內的 agent path 量測（2026-12-12，見 BENCHMARKS.md）：`true` 12.91 ms（zsh + snapshot）對 2.27 ms（rush prefix）；`grep -n needle big.txt` 22.59 對 2.52。兩組數字的量測時間與條件不同，不要混用。

**zsh 的原因（6,000 筆樣本，2026-12-13）**

| 原因 | 次數 |
|---|---:|
| `grep`（snapshot 的 function，見 README） | 2126 |
| 命令名稱不是字面值 | 184 |
| `find`（snapshot 的 function） | 65 |
| `which`（zsh builtin，會回報 alias 與 function） | 22 |
| 不支援的 `${...}` 形式 | 22 |
| process substitution | 17 |
| `source` | 9 |
| `diff`（alias） | 8 |
| pipeline 最後一段會改變 shell | 7 |
| `time` | 6 |

**回退的代價（2026-12-12，BENCHMARKS.md）**：`which git` 在 agent path 上，zsh + snapshot 是 13.55 ms，rush prefix 是 15.93 ms。rush 先判斷、再交給 zsh，會比直接用 zsh 多花約 2.4 ms。所以「交給 zsh」不是免費的，要減少回退。

## 4. 每個內建命令的規則

1. **比對結果**：與系統程式比較 stdout、stderr、結束狀態，C 與 en_US.UTF-8 兩種 locale，包含錯誤情況。
2. **只有證明過的形式在 rush 內執行**。其他形式在做任何 I/O 之前交給真正的程式。
3. **尊重 `PATH`**：`PATH` 前面有同名程式時，執行那個程式。
4. **`RUSH_EXTERNAL=1` 保留**作為關閉內建工具的開關。
5. **guard 必須仍能看到會刪除或覆寫的命令**。注意：現在的 guard（`src/guard.rs`）只擋 `sudo`、`doas`、`dd`、`diskutil`、`mkfs*`、目標在 Git root 之外的 `rm`/`rmdir`/`unlink`、`find -delete`、`git reset --hard`、`git clean -f`。它**不擋** `mv` 覆寫、`chmod`，也不擋 `>` 覆寫檔案。issue 007 要先決定這些的處理方式。
6. **不新增 crate**，除非使用者決定。
7. **互動模式保留外部程式**。互動模式的每個命令都是獨立 process，才能用 Ctrl-C 與 Ctrl-Z。
8. **agent 模式與 zsh 的結果必須相同**。目前有數項不同（glob、排序、BOM），由 [011](issues/011-agent-mode-differs-from-zsh.md) 處理。在 011 完成之前，agent 不使用 rush。

## 5. 順序

順序由 `rush:console` 排定。

| 順序 | 議題 | 效果 | 大小 | 依賴 | 狀態 |
|---:|---|---|---|---|---|
| 1 | [001 依形式量覆蓋率](issues/001-measure-coverage-by-form.md) | 量出 M2 的真實數字；不改執行結果 | 小 | — | 未開始 |
| 2 | [002 grep 多檔與資料夾](issues/002-grep-many-files.md) | 多檔與 `-r` 的 grep 不再交給 zsh | 中 | D1 | 進行中（分支 `claude/grep-many-files-990d5a`，未審查） |
| 3 | [011 agent 模式與 zsh 不同的結果](issues/011-agent-mode-differs-from-zsh.md) | 修正 glob、排序、BOM 等差異；差分測試找出同類問題 | 中 | — | 未開始 |
| 4 | [003 其他原因的 zsh 回退](issues/003-fewer-zsh-fallbacks.md) | 減少 zsh 回退（6,000 筆樣本中，命令名稱是變數 184 筆、`which` 22 筆、`time` 6 筆等） | 中 | 001、011 | 未開始 |
| 5 | [008 試行與推出](issues/008-trial-and-rollout.md) | 讓 agent 實際使用 rush，並有追蹤與關閉方式 | 中 | 001、002、003、011 | 未開始 |
| 6 | [010 原生工具的安全](issues/010-native-tool-safety.md) | `panic` 不結束整個 shell；記憶體、Ctrl-C、逾時、錯誤回報清楚 | 中 | 008 | 未開始 |
| 7 | [004 小工具第一組](issues/004-small-tools-group-1.md) | `sleep`、`cp`、`date`、`base64`、`timeout`、`tee`、`shasum` 不再啟動程式 | 中 | 008、010 | 未開始 |
| 8 | [005 xargs 與 awk 子集](issues/005-xargs-and-awk-subset.md) | `xargs` 與常見 `awk` 程式不再啟動程式 | 中 | 004、008、010 | 未開始 |
| 9 | [006 jq 子集](issues/006-jq-subset.md) | 常見 `jq` 形式不再啟動程式 | 大 | 008、010 | 未開始 |
| 10 | [007 檔案與系統狀態](issues/007-file-and-system-state-tools.md) | `rm`、`mv`、`chmod`、`diff`、`du`、`df`、`pgrep` | 中 | 004、008、010 | 未開始 |
| 11 | [009 無 fork 的 pipeline](issues/009-pipelines-without-fork.md) | 每個屬於工具的段少一次 fork，約 1 ms | 大 | 004、005、008、010 | 未開始 |

為什麼是這個順序：

- **離開 zsh 最有價值**：每個呼叫省下約 10–25 ms（見第 3 節），一個外部程式約 1–2 ms，pipeline 中每個工具段一次 fork 約 1 ms。所以先處理會讓 call 留在 zsh 的原因（001、002、003），再做小工具。
- **011 排在 003 與 008 之前**：agent 模式目前有與 zsh 不同的結果，其中 glob 沒有符合時會停止整條命令，這個最嚴重。在它修好之前，agent 不能使用 rush，所以 008 必須依賴 011。
- **008 排在工具之前**：試行與追蹤要先就位，之後新增的每個工具才能在真實 agent 中觀察結果是否相同。
- **010 排在工具之前**：in-process 的工具只要 panic 就結束整個 shell（`panic = "abort"`）。004 之後的工具會在 shell process 內執行更多工作，所以先處理 010。

## 6. 不是目標

- 改寫 `git`、`gh`、`cargo`、`python3`、`uv`、`docker` 等大型程式。
- `perl`。
- 結果無法證明相同的形式。這些形式交給真正的程式，不為了覆蓋率而接手。

## 7. 待使用者決定

**D1：多個檔案與遞迴 `grep` 的輸出順序。**
- 量測（2026-12-13）：用 zsh 執行 `grep -rn`、`grep -rln`、`grep -n` 對多個檔案，30 次執行出現 30 種不同的檔案順序。排序後的行相同；加上 `| head -5` 後，連內容都會不同。
- 選項 A（建議）：rush 使用固定的順序。rush 不需要為了順序回到 zsh。
- 選項 B：rush 把這類呼叫交給 zsh。grep 分支上已有這個選項的實作（未審查）：只要兩個以上的檔案匹配，仍交給 zsh，所以多數多檔搜尋沒有改善。在 3000 個檔案、第二個匹配很晚出現的搜尋中，CPU 為 154 ms，對照為 116 ms（rush:console 提供；對照條件以分支的報告為準）。

**D2：議題的存放位置。**
- repo 目前沒有 git remote，所以議題先是檔案。
- 選項：建立私有的 `faberline/rush` repo，把議題移到 GitHub issues。

**D3：何時對所有 agent 開啟 `CLAUDE_CODE_SHELL_PREFIX`。**
- 在 011 完成、008 試行之後決定。目前這個 session 的環境沒有設定這個變數（只確認了這個 session；使用者的設定檔沒有檢查），所以 agent 目前還沒有使用 rush。

## 8. 索引

- 議題索引：[issues/README.md](issues/README.md)
- 議題檔：[001](issues/001-measure-coverage-by-form.md)、[002](issues/002-grep-many-files.md)、[003](issues/003-fewer-zsh-fallbacks.md)、[004](issues/004-small-tools-group-1.md)、[005](issues/005-xargs-and-awk-subset.md)、[006](issues/006-jq-subset.md)、[007](issues/007-file-and-system-state-tools.md)、[008](issues/008-trial-and-rollout.md)、[009](issues/009-pipelines-without-fork.md)、[010](issues/010-native-tool-safety.md)、[011](issues/011-agent-mode-differs-from-zsh.md)
