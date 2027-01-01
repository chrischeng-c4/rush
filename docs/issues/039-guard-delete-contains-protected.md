# 039 · guard 拒絕刪除包含家目錄或 Git 專案根目錄的資料夾

- 議題：[#330](https://github.com/chrischeng-c4/rush/issues/330)，屬於 [#101](https://github.com/chrischeng-c4/rush/issues/101)
- 優先：P0
- 狀態：已實作（`src/guard.rs`，測試見 `src/guard.rs` 與 `tests/agent_guard.rs`）

## 決策紀錄

1. **移除垃圾桶規則（維護者 2026-12-31 決定，[#330](https://github.com/chrischeng-c4/rush/issues/330)）**：agent guard 下的 `rm`、`rmdir`、`unlink` 改為與 zsh 一致直接刪除。
2. **拒絕刪除包含家目錄或 Git 專案根目錄的資料夾（維護者 2027-01-01 決定，[#330 留言](https://github.com/chrischeng-c4/rush/issues/330#issuecomment-8272920056)）**：例如 `rm -rf ~/Repos`。理由：改為直接刪除後救不回來。已知代價：放有 git clone 的暫存資料夾也會被擋，需要另外處理。
3. **目前工作區「裡面」含其他 Git 根目錄時維持放行（維護者 2027-01-01 決定，[#330 留言](https://github.com/chrischeng-c4/rush/issues/330#issuecomment-8273014697)）**：例如建置工具下載的原始碼、submodule、`target/`、`vendor/` 內的 repo。已知代價：工作區裡若有別的 clone，裡面未推送的內容會直接刪除，救不回來。
   - 維護者已於 2027-01-01 在上述留言確認維持放行，本設計與實作皆依此決定完成。

## 適用範圍：哪些命令需要搜尋？

### 1. 非遞迴的 `rm`、`rmdir`、`unlink`

**不需要對目標做子樹搜尋（0 次 `read_dir` 成本）。**

理由：
- 不帶 `-r`／`-R`／`--recursive` 的 `rm` 無法刪除目錄（含 `rm -d`，僅能刪空目錄）。
- `rmdir` 僅能刪除空目錄，對非空目錄必回傳 `ENOTEMPTY`。
- `unlink` 無法刪除非空目錄（在 macOS 上對任何目錄回傳 `EPERM`）。
- 凡是「包含 `$HOME` 或 Git 專案根目錄（含 `.git` 項目）」的資料夾必然非空，非遞迴命令不可能刪掉其內容。
- 例外與既有保護不變：直接指定 `$HOME` 本身、目前 Git 根目錄本身、系統路徑、`~/.Trash` 內容、`.`／`..` 仍一律由既有 `ProtectedSet` 與語法檢查拒絕。

### 2. 遞迴刪除（`rm` 帶 `-r`、`-R`、`--recursive`）

如何判定是否為遞迴：
- 在 `--` 之前的參數中，檢查是否存在 `-r`、`-R`、`--recursive`（含 GNU `rm` 接受的不含糊長選項縮寫 `--r` 至 `--recursiv`）或含 `r`／`R` 的短選項組合（如 `-rf`、`-Rf`、`-fr`、`-vrf`）。
- BSD `rm` 遇到第一個運算元後停止解析選項，但 `PATH` 上若為 GNU `rm`（`grm` 或 Linux `rm`）則會重排選項（如 `rm dir -rf`）。為了 fail-closed，只要 `--` 之前任何以 `-` 開頭的參數含遞迴旗標，皆視為遞迴（即使該字在 BSD `rm` 是檔名，也只多做一次唯讀檢查，無安全性風險）。
- 執行前檢查（`runtime = false`）時，若 `--` 之前出現未知字（例如 `trap 'rm $F <dir>' EXIT` 的變數、展開或雙引號 `trap` 轉出的 `*` 等動態字元），一律保守視為可能遞迴，對其餘寫明的目標照常執行包含檢查。

### 3. 目標本身為符號連結（無結尾 `/`）

- `rm -rf symlink`（結尾無 `/`）只會移除符號連結本身，不會進入目標目錄刪除內容。
- 若 `lstat(target)` 為符號連結且原始運算元無結尾 `/`，**不展開、不搜尋**。
- 若原始運算元有結尾 `/`（如 `rm -rf symlink/`），`resolve_target` 已跟隨至實際目錄，此時依實際目錄照常檢查。

### 4. 目標不存在或不是目錄

- `target` 本身 `ENOENT`（不存在）或不是目錄（一般檔案、FIFO、socket 等）：**不需要搜尋**，直接放行，維持與 zsh 相同的錯誤訊息與結束狀態。

## 檢查演算法

對遞迴 `rm` 的每個已解析目標 `T`（已由左到右解析 symlink 與 `..`，取得 canonical 路徑與 `(st_dev, st_ino)`）：

### 步驟 A：檢查 `T` 是否包含 `$HOME`（O(depth)，不走訪目錄樹）

1. 若 `$HOME` 可解析為實際路徑 `H`，收集 `H` 的所有祖先路徑與各自的 `(st_dev, st_ino)`（從 `/` 到 `H.parent()`，通常 2–3 次 `lstat`）。
2. 比對 `T`：若 `H.starts_with(T)`（且 `T != H`；`T == H` 已由家目錄規則擋下），或 `T` 的 `target_id` 出現在 `H` 的祖先 `(st_dev, st_ino)` 集合中，立即拒絕（`Verdict::Deny`）。
3. 即使 `T` 位於目前 Git 工作區內，步驟 A 仍一律執行（成本趨近 0，可防止有人在 `/` 或 `/Users` 初始化 `.git` 後誤刪家目錄祖先）。

### 步驟 B：判斷是否免除子樹 Git 根目錄搜尋（目前工作區內部例外）

依維護者 2027-01-01 決定（[#330 留言](https://github.com/chrischeng-c4/rush/issues/330#issuecomment-8273014697)）：
- 若目前執行目錄有 Git 工作區根目錄 `W = workspace_root(&effective_cwd)`（含包裝程式 `env -C` 前的 `orig_cwd` 時，**僅限目標嚴格位於 `effective_cwd` 所屬工作區 `W` 之內**，且不得等於任何受保護的 Git 根目錄）：
  - 確認 `T` 嚴格位於 `W` 底下（以解析後路徑 `T != W && T.starts_with(W)`，**同時**檢查 `W` 的 `(st_dev, st_ino)` 存在於 `T` 的祖先 `ids` 內，且 `T.target_id != W_id`）。
  - 符合條件時，跳過步驟 C 的子樹搜尋，維持放行。
- 若不在任何 Git 工作區內，或 `T` 在 `W` 之外（例如 `~/Repos`、`../other-repo`、`/tmp/some-clone`），或 `T == W`（已由既有規則擋下）：**必須執行步驟 C**。

### 步驟 C：有上限的廣度優先搜尋（BFS）尋找目標內的 Git 根目錄

#### 為什麼用 BFS 而不是 DFS

像 `rm -rf ~/Repos` 這類目錄，裡面往往同時有大型非 Git 資料夾（如編譯輸出、依賴快取）與位於第 1 層的專案 repo（如 `~/Repos/rush/.git`）：
- **BFS** 逐層掃描，先檢查 `T/.git`（深度 0），再檢查 `T/*/.git`（深度 1），即使旁邊有 50,000 檔的非 Git 資料夾，也能在 **< 0.1 ms** 內命中並提前終止。
- **DFS** 若先進入大型非 Git 資料夾，必須掃完數萬筆項目才看到同層的專案 repo，實測慢超過 1,000 倍。

#### 如何辨識 Git 根目錄（含 worktree 的 `.git` 檔案）

對走訪到的每個目錄 `D`（深度從 0 開始，`D = T` 為深度 0）：
1. 呼叫 `std::fs::read_dir(D)` 逐筆讀取目錄項。
2. 比對項目名稱是否為 `.git`：
   - 在 macOS 採不分 ASCII 大小寫比對（`eq_ignore_ascii_case(".git")`），與 APFS 預設不分大小寫一致。
   - 在 Linux 等區分大小寫檔案系統精確比對 `".git"`。
3. 命中 `.git` 項目時：
   - 若為**目錄**（一般 Git repository）：立即判定 `D` 是 Git 根目錄，**停止搜尋並拒絕**。
   - 若為**一般檔案**（Git worktree 或 submodule 的 `.git` 檔案，內容為 `gitdir: ...`）：讀取前 8 bytes（或判斷前綴 `gitdir:`，允許前導空白）；若符合 `gitdir:` 或讀取失敗（權限不足等 fail-closed），立即判定 `D` 是 Git 根目錄，**停止搜尋並拒絕**。若為完全無關的一般檔案（非 `gitdir:`），則不視為 Git 根目錄。
   - 若為**符號連結**（`.git -> ...`）：刪除 `D` 仍會移除整個工作樹，視同 Git 根目錄並**拒絕**。
   - 註：裸儲存庫（bare repository，無 `.git` 而直接含 `HEAD`、`objects/`、`refs/`）不在本次 `.git` 規則範圍內，列為已知限制。
4. 走訪子目錄時**絕不跟隨符號連結**：
   - 使用 `DirEntry::file_type()`（Unix 上直接讀取 `d_type` 或 `lstat`，不跟隨 symlink，且在 APFS 上幾乎零額外 `stat` syscall）。
   - 僅當 `ft.is_dir()`（代表真實目錄，非 symlink）時，才把子目錄加入 BFS 佇列。這與 `rm -rf` 本身不跟隨內部 symlink 的語意一致，也避免 symlink 迴圈。

#### 搜尋上限（確定性配額，不用 wall-clock timeout）

不用 wall-clock 計時當上限，因為高併發 agent 負載下（load average 可達 14–22）會造成相同目錄時而通過、時而拒絕。改用三個確定性上限：

| 上限 | 建議值 | 理由 |
|---|---:|---|
| `MAX_SCAN_DIRS` | `10,000` 個目錄 | 涵蓋單一專案大型編譯輸出與依賴樹，避免大量空目錄造成過多 `open`/`readdir` |
| `MAX_SCAN_ENTRIES` | `100,000` 個目錄項 | 單一 `cargo-target`（2,000–7,000 項）與一般 50,000 項暫存樹皆可在數十毫秒內掃完；項目上限觸發時約 72 ms CPU（p95 133 ms），目錄上限觸發時則更高（見下方實測與複審補充） |
| `MAX_SCAN_DEPTH` | `64` 層 | 防止極深巢狀目錄耗盡記憶體或時間 |

#### 超過上限或讀不到時的處理（一律 Fail-Closed 拒絕）

| 狀況 | 處理 | 訊息要點 |
|---|---|---|
| 找到 `.git`（深度 0 或深度 >= 1） | `Verdict::Deny` | 指出目標包含（或本身即為）Git 根目錄 `<路徑>`，並提示若必須刪除請由使用者自行處理 |
| 超過 `MAX_SCAN_DIRS`、`MAX_SCAN_ENTRIES` 或 `MAX_SCAN_DEPTH` | `Verdict::Deny` | 說明目標目錄過大（超過搜尋上限），guard 無法確認裡面不含 Git 根目錄；建議刪除較小的子目錄 |
| `read_dir` 或讀取項目型別失敗（`EACCES`、`EPERM`、I/O 錯誤等） | `Verdict::Deny` | 說明無法讀取 `<目錄>`，無法確認裡面不含 Git 根目錄（fail-closed） |
| 目標本身 `ENOENT`（不存在）或 `ENOTDIR`（非目錄） | 放行 | 不存在或非目錄不會刪除資料夾內容，交給 `rm` 回報與 zsh 相同的結果 |

### 靜態檢查（`runtime = false`）與執行時檢查（`runtime = true`）

- 寫明字面路徑時，`agent-prefix` 直接執行會掃描 **3 次**（`src/agent.rs` 靜態檢查 `guard::check` 1 次，加上 `src/shell.rs` 執行時的 2 次：`run_simple` 內的 `check_argv` 與啟動內建工具或外部程式前的 `deny_argv`）；交給 `zsh` 時掃描 **2 次**（`guard::check` 與 `deny_elsewhere` 內的 `guard::check`）。保留最後一次檢查，本 PR 不合併掃描。
- 單次判斷內（例如 `values::second_look`、`env` 雙讀、重複運算元）會透過 `ScanCacheGuard` 快取同一 `(target, limits)` 的掃描結果，避免同一判斷內重複走訪。但 `check()` 與執行時檢查之間**刻意不共用快取**，以確保同一條命令裡前面的操作（如 `mv repo dir && rm -rf dir`）在 `rm` 執行前仍會重新檢查。
- 目標為變數或樣式時：
  - 由 rush 執行時，`check()` 回傳 `Runtime`，展開後在 `deny_argv()` 以實際展開路徑執行步驟 A–C。
  - 交給其他 shell 或在 `sh -c` 內時，`Runtime` 維持拒絕（與既有規則一致）。
- 包裝程式換目錄（如 `env -C`）時，目標已先依實際執行目錄解析，再做步驟 A–C。

## 大型資料夾成本量測（唯讀，不刪除）

### 環境與方法

- 執行檔：以 `rustc -O` 編譯之獨立唯讀基準程式（僅呼叫 `std::fs::read_dir` 與 `DirEntry::file_type`，不建立或刪除受測目標，量測結束僅清除測試自建的 `/tmp/rush-bench-*`）。
- 機器負載（`uptime`）：
  - 合成樹與 BFS/DFS 對照：`load averages: 3.27 10.66 10.80`
  - 真實 `/tmp/cargo-target` 量測：`load averages: 4.61 10.08 10.58`
- 時間量測：分別記錄實際經過時間（`Instant::now`）與程序 CPU 時間（`getrusage(RUSAGE_SELF)`，user + sys）。

### 實測結果

| 目標 | 策略 / 上限 | 樣本數 | 結果 | 掃描量 | Wall 中位數 (p95) | CPU 中位數 (p95) |
|---|---|---:|---|---|---:|---:|
| 本 repo worktree 根目錄（含 `.git` 檔案） | BFS，20k dir / 200k entry | 15 | 命中 `.git`（深度 0） | 1 dir / 18 entries | 0.03 ms (0.05 ms) | 0.03 ms (0.05 ms) |
| 單一專案編譯輸出 `/tmp/cargo-target/52/228b11ecae4a4e` | BFS，20k dir / 200k entry | 15 | 通過（無 `.git`） | 82 dirs / 6,891 entries | 5.78–7.59 ms (7.44–9.13 ms) | 5.77–7.56 ms (7.27–9.11 ms) |
| 單一專案編譯輸出 `/tmp/cargo-target/rusterm-main` | BFS，20k dir / 200k entry | 15 | 通過（無 `.git`） | 362 dirs / 2,019 entries | 7.63 ms (21.68 ms) | 7.62 ms (15.30 ms) |
| 合成樹 10k 檔（`/tmp/rush-bench-10k`） | BFS，20k dir / 200k entry | 15 | 通過 | 526 dirs / 10,525 entries | 13.51 ms (18.12 ms) | 13.51 ms (18.11 ms) |
| 合成樹 50k 檔（`/tmp/rush-bench-50k`） | BFS，20k dir / 200k entry | 10 | 通過 | 2,101 dirs / 52,100 entries | 56.79 ms (78.11 ms) | 56.73 ms (78.02 ms) |
| 合成樹 50k 檔（上限 20k entries） | BFS，10k dir / 20k entry | 10 | 超限拒絕 | 818 dirs / 20,001 entries | 20.34 ms (21.18 ms) | 20.31 ms (21.17 ms) |
| 整個 `/tmp/cargo-target`（建議上限 10k/100k） | BFS，10k dir / 100k entry | 10 | 超限拒絕 | 477 dirs / 100,001 entries | 72.04 ms (625.20 ms) | 72.04 ms (132.53 ms) |
| 整個 `/tmp/cargo-target`（上限 20k/200k） | BFS，20k dir / 200k entry | 10 | 超限拒絕 | 562 dirs / 200,001 entries | 138.63 ms (598.17 ms) | 137.39 ms (188.01 ms) |
| 整個 `/tmp/cargo-target`（無上限對照） | BFS，無上限 | 5 | 深度 6 命中 `.git` | 37,316 dirs / 1,041,510 entries | 6,365.50 ms (6,457.48 ms) | 2,061.03 ms (2,083.25 ms) |
| 模擬 `Repos`（50k 檔雜物目錄 + 第 1 層專案 `.git`） | **BFS** | 15 | 命中 `.git`（深度 1） | 2 dirs / 3 entries | **0.03 ms** (0.05 ms) | **0.03 ms** (0.06 ms) |
| 模擬 `Repos`（同上） | **DFS** | 10 | 命中 `.git`（深度 1） | 2,103 dirs / 52,103 entries | **53.88 ms** (68.23 ms) | **53.88 ms** (68.23 ms) |

### 吞吐與結論

- 吞吐量：在熱快取下約 **78 萬 – 139 萬 entries/s**（每 10,000 個目錄項約 7–13 ms CPU）。
- 常見工作負載（單一專案 `cargo-target`，占 #330 統計之工作區外刪除約 20.5%）僅需 **6–8 ms CPU**，且可完整掃完放行。
- 誤刪父目錄（例如 `rm -rf ~/Repos`）因採 BFS，於第 1 層即在 **< 0.1 ms** 內命中並拒絕。
- 超大型目錄的實際成本（含複審更正）：
  - 先前寫的 **~72 ms CPU（p95 133 ms）** 僅反映項目上限（`100,000` entries，如 `/tmp/cargo-target` 的 477 個目錄）觸發時的成本。
  - 獨立複審（2027-01-01）實測大量空／小目錄樹（接近 `MAX_SCAN_DIRS = 10,000` 上限）時：**7,000 個資料夾**的目錄只掃一次約 **140 ms CPU**，`agent-prefix` 直接執行因掃描 **3 次**（`guard::check` 1 次與 `src/shell.rs` 的 `check_argv`、`deny_argv` 各 1 次）合計約 **402 ms CPU**，交給 `zsh` 時掃描 **2 次**；超過 `10,000` 個資料夾上限時單次約 **306 ms CPU**。
  - 無上限掃描整個 `/tmp/cargo-target`（超過 100 萬項）則會耗費 **2.06 s CPU / 6.37 s wall**。
- 非遞迴 `rm`、`rmdir`、`unlink`、刪除符號連結本身、以及刪除目前工作區內子目錄，皆為 **0 次額外 `read_dir`**。

## 已知代價與限制

- **放有 git clone 的暫存資料夾會被擋**：例如 `/tmp/work/some-clone`（在目前工作區外）執行 `rm -rf /tmp/work` 會被拒絕，需改用其他方式或由使用者處理。
- **目前工作區內的獨立 clone**：依 2027-01-01 決定，目前工作區內的子資料夾即使含其他 `.git`（例如建置工具下載的原始碼、submodule 或測試 clone），仍維持放行；若工作區內有未推送的獨立 clone，刪除其上層子目錄後無法救回。
- **超過搜尋上限的非 Git 大型資料夾會被擋**：例如超過 10,000 個目錄或 100,000 筆項目的工作區外資料夾會因超限拒絕，需分層刪除子目錄。
- **同一條命令先移動 repo 再刪除**：例如 `mv repo dir && rm -rf dir`，靜態檢查當下尚看不到後面的移動結果。若由 rush 自行執行，`deny_argv` 會在 `rm` 啟動前重新掃描並攔截；但若整條命令交給其他 shell 或包在 `sh -c` 內執行，靜態檢查無法看見後續移動造成的內容變化。
- **裸儲存庫（bare repo）與權限受限目錄**：無 `.git` 的 bare repo 不會被此規則攔截；含無法讀取子目錄的目標一律 fail-closed 拒絕。
- **TOCTOU 競態**：與既有路徑解析相同，若在 guard 檢查後、實際 `rm` 執行前有外部程序置換目錄內容，guard 無法防止（guard 用於防止 agent 誤操作，不是沙箱）。

## 驗證測試案例

所有刪除測試皆僅在自建暫存目錄內執行，搭配假 `HOME` 與替身程式（見 `src/guard.rs` 的 `recursive_rm_checks_home_and_git_root_containment`、`recursive_rm_enforces_scan_limits_fail_closed` 與 `tests/agent_guard.rs` 的 `recursive_rm_denies_dir_containing_home_or_git_root`）：
1. 拒絕刪除包含假 `HOME` 的祖先資料夾（含大小寫／別名／symlink + 結尾 `/`）。
2. 拒絕刪除包含 Git 目錄（`.git/`）與 Git worktree（`.git` 檔案含 `gitdir:`）的父資料夾（如模擬 `~/Repos`）及工作區外的 Git 根目錄本身。
3. 目前工作區內的子資料夾含有 `.git/` 或 `.git` 檔案（submodule / 建置下載源碼）時維持放行。
4. 非遞迴 `rm`、`rm -d`、`rmdir`、`unlink` 不觸發子樹搜尋；`rm -rf symlink`（無結尾 `/`）指向含 Git 根目錄的資料夾時只刪連結而放行；加結尾 `/` 時拒絕。
5. 超過 `MAX_SCAN_DIRS`、`MAX_SCAN_ENTRIES`、`MAX_SCAN_DEPTH` 時 fail-closed 拒絕（單元測試可注入較小上限以快速驗證）。
6. 目標內含不可讀子目錄（`chmod 000`）時 fail-closed 拒絕；目標本身不存在時維持放行並與 zsh 一致。
7. 內部的 symlink 目錄不跟隨（不造成迴圈、也不誤判指向外部 repo 的無害 symlink）。
