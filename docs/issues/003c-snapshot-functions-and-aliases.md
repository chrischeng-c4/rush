# 003c snapshot 的 function 與 alias

- 狀態：進行中（#369：補上 Claude Code 2.1.358 `grep` / `find` 範本與辨識，`KNOWN_GREP_VERSIONS` 現含 2.1.346 / 2.1.350 / 2.1.358、`agent_find` 含舊版與 2.1.358；修正已知 `find` 回退原因；保留無害 `diff` alias；未知版本回退 `function not known`）
- 優先級：P0
- 依賴：001、011

## 2026-12-29 的更新（#369：Claude Code 2.1.358）

以本地 Claude Code 2.1.358 的匿名化 snapshot 函式區塊對照既有 fixture（`claude_grep_function_v2.1.346.txt`、`claude_grep_function_v2.1.350.txt`、`claude_find_function.txt`）。

### `function grep`（hash `0x64b2f58f0b9d8778`）與 2.1.346 / 2.1.350 的差異

1. **開頭新增選項撞檔名檢查（`local _cc_a _cc_s` 狀態機）**：在碰到有效 `--`（`_cc_s=y` 時的 `--`）之前，對每個長度 ≥ 2 且以 `-` 開頭的參數檢查 `./${_cc_a%%/*}` 是否存在或為 symlink（`-L` 或 `-e`）；命中則輸出 `grep: <arg>: not run: a file here has the name of this option; put ./ before file names (./* for *), or spell the option another way` 至 stderr 並回傳 2（僅由 `[EFGHLPRchilnoqrsvwx]` 組成的短旗標保持 `_cc_s=y`，其他以 `-` 開頭參數設 `_cc_s=n` 使緊接的 `--` 不終止檢查）。
2. **委派 `command grep` 的前篩模式新增 5 項（僅限 2.1.358 啟用）**：`-*-decompress`、`-*-fuzzy`、`-*-fuzzy=*`、`-*-hexdump`、`-*-hexdump=*`（原本已有 `-*-filter*`、`-*-pager*`、`-*-view*`、`-*-format-open*`、`-*-config*`、`---*`、`-@*`、`-*-save-config*`、`-[Zz]*`、`-[!-]*[Zz]*`、`--null`、`--null-data`）。`grep_args` 前置的 `matches_command_grep_case` 過濾只套用於 2.1.358，保留 2.1.346 / 2.1.350 在單檔等價形式（如 `-efoo-fuzzy`、`-efoo-filter`、`-efoo-pager`、`-efoo-view`、`-efoo-config`）原本由 Rush 接手的路由；而 `search_ok` 對遞迴或過濾搜尋（`-r` / `-R` / `--include` / `--exclude` / `--exclude-dir`）仍套用舊版委派前篩，因反例 `grep -r -efoo-filter sub` 在有 `.gitignore` 時會與 BSD `command grep` 結果不同（ugrep 忽略 `.gitignore` 內檔案，`command grep` 會搜尋）。前篩比對改用 `chars()` 逐字元檢查，避免多位元 UTF-8 字元造成未檢查位元組切片 panic。
3. **新增 `_cc_m` 的 `w` 旗標與非遞迴預設 `-J1`**：遞迴形式（`-r`/`-R`/`--recursive`/`--dir*=rec*`）不加 `-J1`；非遞迴含 `-l`/`-L` 加 `-J1 --directories=read`；其餘非遞迴加 `-J1`（單執行緒固定參數順序，與 Rush D1 固定順序相容）。
4. **新增 `_cc_y` 與 `-Y`（`--empty`）**：參數不含 `-P`/`--perl*`/CR 且符合 `*'^'*'$'*` 時，對 `ugrep` 補上 `-Y`；Rush 原已對可匹配空字串的模式（如 `^$`）回退 zsh，而必含實體字元的 `^...$` 形式經本機 Claude ugrep 驗證加與不加 `-Y` 輸出、stderr 與結束狀態一致。
5. **`~/Library/Containers` 與 `~/Library/Group Containers` 排除與提示不變**：cwd 或目標為 `$HOME`、`$HOME/Library`、上層目錄或 `/` 時，Rush 維持交給 zsh 執行原函式以保完全一致。

### `function find` 與舊版（`claude_find_function.txt`）的差異

1. **在兩個 `-x`（`@CLAUDE1@`、`@CLAUDE2@`）分支最前面新增 `-prune` + `-delete` 拒絕判斷**：當 `[[ " ${1+$*} " == *' -prune '* && " ${1+$*} " == *' -delete '* ]]` 成立時，印出 `find: -prune does nothing with -delete, because -delete visits each folder's contents first. Nothing was deleted. Use -exec rm {} + in place of -delete.` 至 stderr 並回傳 2（不執行 `bfs`；兩個 helper 皆不可執行時走 `else command find` 不觸發此拒絕）。
2. **其餘排除、提示、啟動參數與狀態碼不變**：`Library/Containers`、`Library/Group Containers` 排除條件、提示訊息、`bfs -S dfs -regextype findutils-default` 及 >127 狀態映射為 2 均與舊版相同。
3. **與 Rush guard 的關係**：真正的 `find ... -delete` 仍先由 guard 攔截；若參數值含空白使 guard 放行唯讀查詢（例如 `find data -name 'a -prune b -delete c'`），Rush 依版本旗標在執行 `bfs` 前給出相同拒絕與狀態碼 2。

### 辨識策略評估（為何不改用非整段雜湊／寬鬆辨識）

- **方案 A（特徵片段／關鍵字比對，如只認 `ARGV0=ugrep` 或 `ARGV0=bfs`）**：**不採用**。2.1.358 的改動本身就是反例——若只認核心執行行，Rush 會靜默略過新增的選項撞檔名拒絕、`-Y` 空匹配與 `-prune -delete` 拒絕，違反「執行時從不猜測」的 P0 正確性原則。
- **方案 B（完整 zsh AST 語意等價分析）**：**不採用**。需要驗證任意參數展開、glob、子 shell 與 `set --` 變動，工程與誤判風險遠高於維護版本化 fixture 與比對測試。
- **方案 C（標準化路徑與已知微差＋版本化表＋診斷曝光，採用）**：只正規化已核對位置的執行檔路徑（`grep` 嚴格比對兩個 `-x` 分支與對應 `ugrep` 行上的程式字詞完全一致，拒絕任何多出選項、空白變動、對調程式或順序與額外分支；`find` 亦核對完整範本與兩種 `jobs -Z` 變體），以 `KNOWN_GREP_VERSIONS` 與 `agent_find` 多版本範本保存各已驗證版本；未知版本必退回 zsh。載入 snapshot 時函式內容不會執行，故 `check_snapshot_env` 區分函式範圍與最外層命令（追蹤巢狀 `{}`、引號、註解、here-document、單行函式與 `guard::encoded_function`）：
  1. 名稱被重新定義才回退：定義了名為 `printf`（`grep`、`find`）或 `echo`（`find`）的函式，或同名別名（不含別名的值，例如 `alias -- grt='cd "$(git rev-parse --show-toplevel || echo .)"'`）；`alias -g`／`alias -s` 亦回退。
  2. 最外層命令（不在任何函式內）若出現獨立字詞 `IFS`（`find`）、或呼叫 `disable`/`unfunction`/`enable`/`zmodload`/`eval`/`source`/`.`（兩者），或函式範圍無法確定（未閉合大括號／引號／here-document），保守退回 zsh（真正的刪除動作仍由 guard 攔截）。
  3. 其他使用者函式內容裡出現 `echo`、`printf`、`IFS`、`read`、`eval` 等，一律不算覆寫。
  在 2.1.358 `opt_guard` 下，多檔 `grep` 送出任何結果前會先檢查單檔委派時產生的參數（如 `-H`/`-h`/`-c`）是否撞到 `.` 內同名檔案，可能撞名時先交給 zsh，避免部分輸出後漏檔。若在檢查之後、單檔委派之前才出現同名檔案（TOCTOU），子 zsh 函式會回傳狀態 2，`src/agent_grep.rs` 會將其視為失敗（輸出 `rush: grep: <file>: not searched (the function of zsh failed), the result is incomplete` 並回傳狀態 2），絕不會漏檔又回報成功。

### 效能證據（release 新舊交錯量測與彙總樣本）

#### 1. release 版新舊交錯量測（實測）

- 環境：macOS，Rust `1.99.1`，`--release --locked`，關閉 daemon（`RUSH_DAEMON_DIR` 指向不存在目錄），`LC_ALL=C`，2.1.358 snapshot fixture（假 helper 轉接 `/usr/bin/grep` 與 `/usr/bin/find`），`N = 40` 次，每輪交錯順序執行（偶數輪 `base -> new`、奇數輪 `new -> base`）。
- 版本：
  - `base`：`origin/main`（`6ccdee50`，rush `0.9.5`）
  - `new`：`fix/snapshot-369`（`4808895`，rush `0.9.5`）
- 系統負載（load average）：開始 `7.31 / 6.76 / 8.99`，結束 `7.52 / 6.81 / 8.99`。
- 以 `RUSH_AGENT_TRACE` 確認實際路由，CPU 時間以 `RUSAGE_CHILDREN`（`user + sys`）量測，取中位數：

| 命令 | `base` 路由 | `new` 路由 | `base` 經過時間 | `new` 經過時間 | `base` CPU | `new` CPU | 差異（`new - base`） |
|---|---|---|---|---|---|---|---|
| `cat f.txt`（對照組） | `rush` | `rush` | 5.59 ms | 5.33 ms | 4.41 ms | 4.04 ms | 經過 -0.26 ms / CPU -0.37 ms |
| `grep -c hello f.txt` | `zsh`（`function not known`） | `rush` | 19.12 ms | 5.37 ms | 13.06 ms | 4.03 ms | 經過 **-13.75 ms（-71.9%）** / CPU **-9.03 ms（-69.1%）** |
| `find . -name f.txt` | `zsh`（`function not known`） | `rush` | 17.73 ms | 11.72 ms | 12.22 ms | 8.58 ms | 經過 **-6.01 ms（-33.9%）** / CPU **-3.64 ms（-29.8%）** |

#### 2. 去識別化彙總樣本（`rush stats --json`）

以本機既有 daemon 彙總數字（build `4fd18c28`，`0.9.5`）整理，未讀取或寫出任何使用者命令內容：

- 分母：`total_calls = 770,163`（其中 `fallback_zsh_calls = 147,630`、`fallback_bash_calls = 128,666`、`fallback_sh_calls = 12,981`、`rush_inproc_calls = 2,987`、`rush_daemon_calls = 169`、`rush_ext_calls = 477,008`、`blocked_calls = 722`）。
- 原先因 `function not known` 回退 zsh 的次數（`top_fallbacks`）：
  - `` `grep' is an alias or a function of the snapshot: function not known ``：**32,583**（占 `total_calls` 4.23%、`fallback_zsh_calls` 22.07%）。
  - `` `find' is an alias or a function of the snapshot: function not known ``：**459**（占 `total_calls` 0.06%、`fallback_zsh_calls` 0.31%）。
- **限制與誠實說明**：`rush stats --json` 只統計回退原因次數，不包含每次呼叫的參數形式，因此**無法**直接得知上述 32,583 筆 `grep` 與 459 筆 `find` 中，實際有多少比例屬於 Rush 可接手的形式（不包含 `-f`、anchors、`Containers`、撞名、覆寫 `printf`/`echo` 或修改 `IFS` 等保守回退案例）。故 32,583 與 459 僅能作為**受影響呼叫次數上限**；實際可節省 CPU 需以「實際可接手次數 × 單次平均節省 CPU」計算（以上述單檔 `grep`／簡易 `find` 基準而言，單次分別約省 9.03 ms／3.64 ms CPU，實際值會隨檔案大小與 helper 成本而異）。

### 診斷證據

- 未加時間窗時，`rush stats`（人類輸出 `top fallbacks:`）與 `rush stats --json`（欄位 `top_fallbacks`）**同時呈現 `grep` 與 `find` 兩者**的回退原因（`` `grep' is an alias or a function of the snapshot: function not known `` 與 `` `find' is an alias or a function of the snapshot: function not known ``）；修正已知 `find` 不支援謂詞時改記錄 `` `find' is an alias or a function of the snapshot ``，不再誤報 `function not known`。
- 加上時間窗 `--since <window>` 時，`rush stats --since <window>` 人類輸出為 **`Fallback reasons`**，`rush stats --since <window> --json` 對應欄位為 **`current.reasons`**（同樣呈現兩者的回退原因）。
- `rush agent status` 與 `scripts/check-claude-snapshot.sh`（底層呼叫 `--agent-grep-hash`）**目前只檢查 `function grep`，不檢查 `function find`**。
- 目前 repo 尚未有 `rush doctor` 子命令；本議題維持無任何可見 CLI／畫面介面變更（不新增 `rush doctor`，不修改 `rush agent status` 輸出格式）。是否擴充留待維護者決定。

## 2026-12-16 的更新

[021](021-agent-pipelines.md) 的候選版只在比對完整的 Claude find 函式與唯讀參數後，直接啟動函式原本會選用的 `bfs` 或原生 `find`。包含 `$(find ...)`。驗證 helper 路徑、順序、目錄排除、錯誤與狀態碼，並在每次執行時重查可執行權限。自訂定義與未知版本仍交給 zsh。下方的名稱結論為 12 月 14 日的歷史紀錄。

## 原始問題

Claude Code 在 snapshot 裡寫入 function 與 alias。未驗證的函式和 alias 會讓命令交回 zsh。

占全部 call 的 1.4%（83 筆，2026-12-13）：

| 名稱 | 原因 |
|---|---|
| `find` | Claude Code 的 function（內建 bfs）；6,000 筆樣本中 65 筆 |
| `diff` | alias；6,000 筆樣本中 8 筆（alias 含非無害旗標） |
| `g`、`pkill`、`rg` 等 | 次數未量測（合計在 1.4% 內） |

`grep` 的 function 不在本議題：見 [002](002-grep-many-files.md)。

另一件事：使用者的 `.zshrc` 裡的 function 與 alias 也要能用。目前 rush 只在 snapshot 的 alias 與 function 有「無害 alias」例外（README）；要替換 zsh，rush 必須自己執行 snapshot 的 alias 與 function，而不是交給 zsh。

## 範圍

1. **`find`**：確認 snapshot 的 function 與 `find` 的 bfs 行為相同之後，才接手；先從既有形式開始（`-name`、`-type`、`-maxdepth`）。其餘形式交給 zsh（回退）。
2. **`diff`**：alias 是無害旗標時才接手（與 README 的「只加上無害旗標的 alias」相同規則）。
3. **`g`、`pkill`、`rg` 等**：先量出每個名稱的形式與次數，再逐一決定。
4. **執行 snapshot 的 alias 與 function**：這是本議題最大的工作。rush 要能解析並執行 snapshot 裡的 zsh function 內容（zsh 語法，見 003a），或先證明某個 function 可以由 rush 內建版本取代。在證明之前，維持交給 zsh。
5. **版本判斷**：snapshot 的 function 由 Claude Code 產生，可能改版。版本判斷見下面的「Claude Code 更新後的 function」。

## Claude Code 更新後的 function（設計原則 6）

早期只用一個雜湊。現在 `src/agent.rs` 的 `KNOWN_GREP_VERSIONS` 保存已驗證的版本和測試資料路徑。

目標：更新後的 function 不需要人工改程式；在證明之前，回退保留。

提案（rush:console 提出，待使用者確認）：

1. rush 保存每個已知 Claude Code 版本的 function（`tests/fixtures/` 中，一版一份）。
2. 找到的 function 與某一已知版本相同：使用該版本的規則。
3. 不同：回退到 zsh，trace 寫 `function not known`。不以「看起來像」接手。
4. 只有經由 **rush 的新版本發行**才接受新版：發行時附上新版的 fixture 與測試，證明新版與某一已知版的差異，不影響 rush 接手的任何形式（例如只差路徑或版本字串）。
5. **執行時從不猜測**：rush 在執行時不自動接受未知的 function。
6. 發行之前，未知版本的命令回到 zsh，trace 有記錄。

## 不在範圍

- `grep` 的 function（見 002）。
- `ls`、`cat` 等由 rush 內建執行、但不是 snapshot function 的名稱（已在 004 與既有的 TOOLS 中）。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] 每個名稱有一行結論：接手、維持 zsh（回退），或不做，並附理由。
- [ ] 每個接手的 function 或 alias 的版本判斷依「Claude Code 更新後的 function」處理：不認得的版本交給 zsh，trace 寫 `function not known`；更新時不需要手改程式（測試用兩份 fixture 驗證）。
- [ ] 每個接手的形式，C 與 en_US.UTF-8 各與 zsh 比對 stdout、stderr、結束狀態，全部相同。
- [ ] `.zshrc` 的 function 與 alias 的測試：在 snapshot 有定義時，rush 的結果與 zsh 相同（使用測試用的 `.zshrc` 片段，不使用使用者真實的設定檔）。
- [ ] 用 001 的模式重算：本議題的原因次數降到 0，或每個回退寫明理由。

## 風險

- Claude Code 改版會讓雜湊不符，所有相關命令回到 zsh。這是安全的，但會失去速度，而且沒有錯誤訊息（見上面的「更新後的 function」與 008 的版本檢查）。
- 執行 snapshot 的 function 需要理解 zsh 語法與語意。這比單純的 `find` 接手大得多；範圍要先小。
- `find` 的 bfs 順序與 `find` 的 depth-first 順序可能不同（比對時要先確認）。

## 各名稱結論（2026-12-14）

| 名稱 | 結論 | 理由 |
|---|---|---|
| `grep`（Claude Code function） | 版本化雜湊表接手 | 以 `KNOWN_GREP_VERSIONS` 對應 `tests/fixtures/claude_grep_function_v*.txt`；未知版本不猜測，回退 zsh 並記錄 `function not known` |
| `diff`（無害 alias） | 接手 | 僅當 alias 只加 `--color=auto` / `--color` 且輸出非終端機（`CLICOLOR_FORCE` 未設定）時接手；`diff -u`、`--color=always`、`colordiff` 等維持回退 |
| `ls` / `grep`（無害 alias） | 接手 | 沿用既有 `soft_alias` 規則 |
| `find`、`g`、`pkill`、`rg` 及 `.zshrc` 自訂 function / 非無害 alias | 維持回退 | 未知 function 記錄 `function not known` 交給 zsh，執行時從不猜測 |
