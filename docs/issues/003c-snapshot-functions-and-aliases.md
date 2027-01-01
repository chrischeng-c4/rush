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
- **方案 C（標準化路徑與已知微差＋版本化表＋診斷曝光，採用）**：只正規化已核對位置的執行檔路徑（`grep` 嚴格比對兩個 `-x` 分支與對應 `ugrep` 行上的程式字詞完全一致，拒絕任何多出選項、空白變動、對調程式或順序與額外分支；`find` 亦核對完整範本與兩種 `jobs -Z` 變體），以 `KNOWN_GREP_VERSIONS` 與 `agent_find` 多版本範本保存各已驗證版本；未知版本必退回 zsh。載入 snapshot 時函式內容不會執行，故 `build_index` 與 `check_snapshot_env` 共同區分函式範圍與最外層命令（追蹤巢狀 `{}`、引號、註解、here-document、單行函式、`[[ ... ]]` 條件式、`case ... in ... esac` 模式、單詞大括號展開與 `guard::encoded_function`）：
  1. 名稱被重新定義才回退：定義了名為 `printf`（`grep`、`find`）或 `echo`（`find`）的函式，或同名別名（不含別名的值，例如 `alias -- grt='cd "$(git rev-parse --show-toplevel || echo .)"'`）；`alias -g`／`alias -s` 亦回退。
  2. 最外層命令（不在任何函式內）若出現獨立字詞 `IFS`（`find`）、或呼叫 `disable`/`unfunction`/`enable`/`zmodload`/`eval`/`source`/`.`（兩者），退回 zsh。
  3. 函式範圍掃描失敗（例如動態 here-document 分隔符、非 `{ ... }` 函式主體、語意不明的獨立 `{`/`}`）或結尾狀態不完整（未閉合大括號／引號／here-document／`[[ ]]`／`case`）時，**整個索引保守回退**（`idx.ok = false`，清空所有 `soft`／已驗證函式與 `funcs` 豁免，並在不略過函式主體的情況下重掃所有名稱寫入 `idx.names`，確保不得遺漏任何定義名稱且所有命令交給 zsh；真正的刪除動作仍由 guard 攔截）。
  4. 其他使用者函式內容裡出現 `echo`、`printf`、`IFS`、`read`、`eval` 或 `[[ $1 == *{* ]]`／`case` 模式內大括號，一律不誤判為巢狀區塊或覆寫。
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

#### 2. 真實命令樣本靜態路由分析與節省估算（去識別化彙總，零執行）

- **樣本來源與範圍**：本機 Claude Code 對話紀錄共 **31 份** JSONL（剛重灌後的本機資料，時間窗為 UTC `2026-12-31T11:22:58Z` 至 `2027-01-01T05:36:47Z`，約 18.2 小時），共擷取 **1,620 筆** Bash 工具命令作為分母。所有處理皆在本機暫存目錄進行，**未執行任何一筆樣本命令**，亦未在 repo／commit／PR 紀錄任何命令原文、路徑或專案名稱。
- **方法**：以 `rush --agent-coverage`（純靜態路由判斷：執行 `parse_invocation -> load_index -> guard::check -> Check::whole`，零命令執行、零子程序）在隔離暫存目錄下對同一批 1,620 筆命令分別評測 `base`（`6ccdee50`）與 `new`（`e02ae0d`），並同時驗證「2.1.358 測試 fixture snapshot」與「本機最新 Claude Code zsh snapshot」（共 14 份中最新一份）；兩者得到**完全一致**的路由總數與轉移矩陣。另以空白 snapshot 基準分離「受 2.1.358 `grep`/`find` 影響的命令」與「原本即因其他語法回退 zsh／被 guard 擋下的命令」。

##### 整體路由差異（靜態路由實測，分母 `N = 1,620`）

| 路由 | `base`（`6ccdee50`） | `new`（`e02ae0d`） | 差異（`new - base`） |
|---|---:|---:|---:|
| `rush` | 660（40.74%） | 1,054（65.06%） | **+394（+24.32 pp）** |
| `zsh` | 943（58.21%） | 550（33.95%） | **-393（-41.68% 回退）** |
| `blocked` | 17（1.05%） | 16（0.99%） | -1（見下方說明） |

- 路由轉移矩陣（`base -> new`）：`rush -> rush` **660**、`zsh -> rush` **393**（其中 **24** 筆符合管線合併條件）、`blocked -> rush` **1**（該筆在 `base` 因 `grep` 未知退回 zsh 而觸發 `guard-runtime-or-opaque`；在 `new` 改由 Rush 直接執行並由 Rush 執行期護欄把關）、`zsh -> zsh` **550**、`blocked -> blocked` **16**、`rush -> zsh` **0**（零路由倒退）。

##### 依受影響工具分群（於空白 snapshot 下原本可由 Rush 執行的 1,450 筆命令）

在空白 snapshot 下，1,620 筆中有 158 筆原本即走 `zsh`、12 筆原本即 `blocked`（合計 170 筆，10.49%，與 `grep`/`find` 無關）；其餘 **1,450 筆**（89.51%）中，共有 **790 筆**（占總樣本 48.77%）在 `base` 因 2.1.358 `grep`/`find` 未知而無法走 `rush`（含命令替換 `$(...)` 內的呼叫）：

| 群組 | 筆數 | `base` 路由 | `new` 可接手（`rush`） | `new` 靜態接手率 | 仍留 `zsh`／`blocked` |
|---|---:|---|---:|---:|---|
| 僅用到 `grep` | 767 | 762 `zsh`、5 `blocked` | **391**（390 `zsh->rush` + 1 `blocked->rush`） | **50.98%**（`zsh` 回退中 51.18%） | 372 `zsh`、4 `blocked` |
| 僅用到 `find` | 5 | 5 `zsh` | **2**（2 `zsh->rush`） | **40.00%**（樣本數極小） | 3 `zsh` |
| 同時用到 `grep` 與 `find` | 18 | 18 `zsh` | **1**（1 `zsh->rush`） | **5.56%**（樣本數小） | 17 `zsh` |
| 小計（受 2.1.358 影響） | **790** | 785 `zsh`、5 `blocked` | **394**（393 `zsh->rush` + 1 `blocked->rush`） | **49.87%**（`zsh` 回退中 50.06%） | 392 `zsh`、4 `blocked` |
| 未用到 `grep`／`find` | 660 | 660 `rush` | 660 | — | 0 |

##### 估計節省比例與時間（估算，與第 1 節實測分開列示）

- **路由層級節省比例（靜態可接手上限）**：
  - 占全部 Bash 工具命令：**24.26%**（393 / 1,620 由 `zsh -> rush`；含 1 筆 `blocked -> rush` 為 24.32%）。
  - 占 `base` 全部 `zsh` 回退：**41.68%**（393 / 943）。
  - 占「純因 2.1.358 `grep`/`find` 未知造成的 `zsh` 回退」：**50.06%**（393 / 785）。
- **CPU 與經過時間推估（以第 1 節小檔基準單次差值估算，非實測該批命令）**：
  - 若以第 1 節 release 單次中位數差值套算（`grep`：CPU -9.03 ms／經過 -13.75 ms；`find`：CPU -3.64 ms／經過 -6.01 ms；`grep+find` 保守以單次 -9.03 ms／-13.75 ms 計），393 筆 `zsh -> rush` 約省 **3.54 s CPU**（全樣本 1,620 筆平均約 **2.18 ms CPU／次**）與 **5.39 s 經過時間**（平均約 **3.33 ms／次**）。
- **方法限制與誠實說明**：
  1. **靜態上限而非執行期實測**：`--agent-coverage` 不讀取實際目標檔或 stdin，因此未扣除執行期才會觸發的保守回退（非 UTF-8／二進位檔、檔案或 stdin 超過 16 MiB、慢速 stdin 逾 100 ms、cwd 為 `$HOME`/`$HOME/Library`/`/`、`.` 內存在 `./-選項` 同名檔、`GREP_OPTIONS`、helper 不可執行等）；實際執行期接手比例會略低於此靜態上限。
  2. **時間窗短且 `find` 樣本少**：資料取自剛重灌後約 18.2 小時的 31 份對話，工作型態偏重 `grep`（48.8%），`find` 單獨僅 5 筆、`grep+find` 僅 18 筆，代表性有限。
  3. **單次節省量隨工作負載變動**：第 1 節之 9.03 ms／3.64 ms 為無 daemon、小檔基準；大檔搜尋、多檔遞迴或啟用 daemon 時單次節省量會不同。

#### 3. 既有 `rush stats --json` 去識別化長期上限（對照參考）

另列本機既有 daemon 彙總數字（build `4fd18c28`，`0.9.5`）作為長期分母對照，未讀取或寫出任何使用者命令內容：

- 分母：`total_calls = 770,163`（其中 `fallback_zsh_calls = 147,630`、`fallback_bash_calls = 128,666`、`fallback_sh_calls = 12,981`、`rush_inproc_calls = 2,987`、`rush_daemon_calls = 169`、`rush_ext_calls = 477,008`、`blocked_calls = 722`）。
- 原先因 `function not known` 回退 zsh 的次數（`top_fallbacks`）：
  - `` `grep' is an alias or a function of the snapshot: function not known ``：**32,583**（占 `total_calls` 4.23%、`fallback_zsh_calls` 22.07%）。
  - `` `find' is an alias or a function of the snapshot: function not known ``：**459**（占 `total_calls` 0.06%、`fallback_zsh_calls` 0.31%）。
- **跨樣本粗估（估算）**：`rush stats --json` 不含參數形式，32,583 與 459 為受影響呼叫次數上限。若假設第 2 節靜態接手率（`grep` 約 51.0%、`find` 約 40.0%）同樣適用此長期分母，粗估約可接手 **~16.6k 筆 `grep`** 與 **~184 筆 `find`**（合計約占 `total_calls` 2.2%、`fallback_zsh_calls` 11.4%）；惟因第 2 節樣本僅涵蓋 18.2 小時且命令分布不同，此跨樣本推估僅供量級參考。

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
