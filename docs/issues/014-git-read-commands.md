# 014 `git` 讀取命令

- 狀態：已完成（`src/git/{mod,config,objects,index,read}.rs`、`src/zlib_ffi.rs`、`tests/git_read_parity.rs`）
- 優先級：P1
- 依賴：008（試行與追蹤要先就位）、010（in-process 的安全）

> 2026-12-23 起 `git` 的目標是完整原生支援，範圍與階段見 [028](028-git-native.md)。本文件記錄已完成的部分。

## 問題

`git` 是 agent 最常用的程式（33,394 次，2026-12-13，占 Bash 命令的一部分）。使用的分布：

| 命令 | 占 `git` 的比例 |
|---|---:|
| `show` | 13% |
| `diff` | 12% |
| `status` | 11% |
| `log` | 11% |
| `grep` | 7% |
| `ls-tree` | 4% |
| `rev-parse` | 2% |
| `branch`、`ls-files` | 各 1% |

CPU（中位數，2026-12-13，repo 有 247 個檔案）：`git --version` 8.4 ms；`git rev-parse HEAD` 9.3 ms；`git status --short` 13.7 ms；`git log --oneline -20` 11.4 ms；`git diff --stat` 10.2 ms。

`git` 的啟動成本比 `gh` 低，所以每次呼叫省下的 CPU 少；但次數多，累計的上限約 270 s（14 天，粗估）。

## 範圍

依下列順序，每個命令各自一個形式清單，只接手被證明的形式：

1. `rev-parse`（`HEAD`、`--show-toplevel`、`--git-dir` 等常用形式）。
2. `ls-files`、`ls-tree`。
3. `branch`（只讀的列出形式）。
4. `status`（`--short` 與 `--porcelain` 的常用形式）。
5. `show`、`diff`、`log`。
6. `grep`（`git grep`，只接手常用形式）。

其餘形式與選項交給 `git`（回退）。

## 不在範圍

- 會寫入的命令（`add`、`commit`、`switch`、`checkout`、`worktree`、`fetch`、`push`）。那是 [015](015-git-writes-and-network.md)。
- 網路操作。

## 驗收條件

- [x] 不需要任何設定，且 agent 寫的命令不因此改變。
- [x] 每個命令的形式清單，附一個匿名的例子。
- [x] 用一個測試 repo（由測試建立，不使用使用者的 repo）比對 stdout、stderr、結束狀態，與 `git` 相同；C 與 en_US.UTF-8 各一次。
- [x] 測試 repo 包含：`.gitattributes`（eol、textconv、diff driver）、`.gitconfig` 的 `diff.*`、`color.ui`、`core.quotePath`、unicode 檔名、二進位檔、CRLF 檔、重新命名（rename）、submodule、大量檔案（至少 247 個檔案）。
- [x] `status`、`diff` 與 `log` 在有與沒有 `.git/index.lock` 時的行為與 `git` 相同。
- [x] `log --show-signature` 與 `log.showSignature` 的設定：無法證明相同時，交給 `git`。
- [x] `RUSH_TOOL_STRICT=1` 下，接手的形式不印出 `not an in-process form`。
- [x] 量測：每個命令的 CPU 差值寫入 BENCHMARKS.md。

## 已接手形式清單（匿名例子）

1. `rev-parse`：`git rev-parse HEAD`、`--short[=N]`、`--show-toplevel`、`--git-dir`、`--git-common-dir`、`--is-inside-work-tree`、`--is-bare-repository`、`--abbrev-ref`、`--verify [-q]`。
2. `ls-files`：`git ls-files`、`-z`、`--cached`、`--stage`。
3. `ls-tree`：`git ls-tree --name-only -r -t -l -z HEAD [path...]`。
4. `branch`（唯讀）：`git branch`、`--show-current`、`--list`、`-a`、`-r`。`column.ui` 或 `column.branch` 不是 `auto` 或 `never` 時交給官方 git，因為清單可能要排成多欄，或設定值無效。原生處理只在輸出不是終端機時執行，這時 `auto` 沒有作用。同一個設定出現多次時，每個值都要符合。`--show-current` 和 `status` 只在 值無效時交出去（`status` 看的是 `column.ui` 和 `column.status`）（[#238](https://github.com/chrischeng-c4/rush/issues/238)）。
5. `status`：`git status --short`、`--porcelain[=v1]`、`-sb`、`-uno`/`--untracked-files=...`。
6. `show`：`git show HEAD:path`、`--stat`、`--name-only`、`--no-patch`/`-s --format=...`。
7. `diff`：`git diff --name-only`、`--name-status`、`--stat`、純文字 Myers unified diff（遇 binary、rename、CRLF、`.gitattributes` 或不確定縮排 heuristic 時回退）。
8. `log`：`git log --oneline -20`、`-n N`、`--format=...`/`--pretty=...`、`--no-merges`、`a..b`。
9. `grep`：`git grep [-n] [-l] [-i] [-F] [-E] [-G] [-c] [-h] [-e] pattern [-- path...]`。
- `libz.1.dylib` 僅透過 `dlopen` 動態載入（`otool -L` 僅連結 `/usr/lib/libSystem.B.dylib`）。
- 管線輸出 >64KiB 時（`Mode::NoWait`）透過 `Shell::finish_buffered_launch` fork 子程序寫入，避免 pipe deadlock。

### 版本與路徑的判斷（[#221](https://github.com/chrischeng-c4/rush/issues/221)、[#234](https://github.com/chrischeng-c4/rush/issues/234)）

`git diff nonesuch` 在官方 git 是錯誤（128）。rush 原本把它當成沒有符合的路徑，沒有輸出就回傳 0，會讓人以為沒有差異。規則由官方 git 2.54 的行為歸納。`diff` 與 `grep` 完整套用；`log` 與 `show` 只接受一個版本，有路徑或 `--` 時一律交給官方 git。任何一條不成立，就交給官方 git 產生錯誤訊息：

- **沒有 `--`：** 前面的詞是版本，而且工作目錄沒有同名的檔案（檔案也可能叫 `HEAD`）。遇到第一個路徑後，之後的詞都必須是存在的檔案，即使它也是版本名稱。選項也必須在第一個路徑（`grep` 是樣式）之前。
- **有 `--`：** 前面的詞都必須是版本，後面的都是路徑，不必存在。
- `diff` 最多兩個版本；`a..b` 只能單獨出現。
- **結尾是 `/` 的路徑**只對應資料夾裡的檔案，以及子模組本身（依 index 或 tree 記錄的 mode 判斷，不看磁碟，因為子模組可能還沒取出，資料夾也可能已刪除）。
- **特殊寫法**交給官方 git：以 `:` 開頭（例如排除用的 `:!a`）、萬用字元、反斜線、`//`、`/./`、`..`。
- `rev-parse --short` 與 `--verify` 之後必須剛好有一個版本，而且是最後一個參數；其他順序交給官方 git。
- `diff main...HEAD`、`rev-parse` 的 `^HEAD` 與範圍，以及一次要求多種輸出的 `diff`（`-U`、`--stat`、`--name-only`、`--name-status` 寫了兩個以上）交給官方 git。
- 類型改變（檔案、symlink、子模組互換）交給官方 git，因為它印 `T`，而且會分別比對兩邊的路徑。
- `show` 的 `-s` 寫在 `--stat` 或 `--name-only` 後面時交給官方 git。
- `--format=<名稱>` 沒有 `%`，也不是 `oneline`、`short`、`medium`、`full`、`fuller` 時交給官方 git，因為官方接受縮寫和大寫。

bare repo 沒有工作目錄，不檢查同名的檔案。

`log` 與 `show` 的換行：`format:` 只在 commit 之間換行，最後不換行；後面有檔案清單或 `--stat` 時換一行，不空行。`tformat:` 和只寫 `%…` 的格式在每個 commit 後換行。空的格式（`--format=`）不印 commit 的部分，所以 `git show --format= --name-only` 只有檔名。

`medium`、`full`、`fuller` 的內文每行縮排四格，空行也印四個空格；去掉行尾空白與開頭的空行，Tab 展開到 8 的倍數。`short` 印出標題的每一行，不展開 Tab。沒有內文，或有 Tab 的那一行含非 ASCII 字元或控制字元（例如終端色碼）時，交給官方 git。

### 工作目錄的判斷（[#285](https://github.com/chrischeng-c4/rush/issues/285)）

rush 把 `.git` 所在的資料夾當成工作目錄。官方 git 的 `core.worktree` 可以指到別的地方，rush 原本不看這個設定，`git add` 會把錯的檔案內容加入 index，狀態是 0。現在先確認兩者相同，不同就在產生任何效果之前交給官方 git。這個檢查在開啟 repo 時做，所以讀取和寫入的命令都適用。規則由官方 git 2.54 的行為歸納：

- 相對路徑從 git 目錄算起，symlink 要解開後再比較。指到同一個資料夾時由 rush 執行；submodule 都是這樣。
- 指到別的資料夾、不存在的路徑、檔案或空的值，交給官方 git（`config-core-worktree`）。只寫名稱、沒有 `=` 時，官方 git 會報錯，rush 當成讀不懂的設定檔（`config-file`）。
- 只看 repo 自己的設定檔。官方 git 不看全域與系統設定裡的 `core.worktree`。
- linked worktree 不看 `core.worktree` 和 `core.bare` 的值，工作目錄就是它自己的資料夾。
- 不是 linked worktree，而 `core.bare` 是 true 時，`.git` 旁邊的資料夾不是工作目錄。git 目錄叫 `.git`，或值是 rush 不認得的寫法（例如 `2`）時，交給官方 git（`bare`）。`.git` 是檔案、指到 `.bare` 之類的 bare repo 時（常見的多 worktree 配置），當成 bare repo 執行：`log`、`branch`、`worktree list` 等由 rush 處理，需要工作目錄的命令交給官方 git。
- bare repo 又設定了 `core.worktree` 時交給官方 git，因為它會印警告。
- `.git` 是 symlink 時交給官方 git（`repository`）。rush 原本會略過它，改用外層的 repo，`git add` 因此寫到外層的 index。
- `extensions.worktreeConfig`、`GIT_DIR`、`GIT_WORK_TREE` 和 `--work-tree` 原本就交給官方 git。

### `.mailmap`（[#297](https://github.com/chrischeng-c4/rush/issues/297)）

`.mailmap` 讓 git 印出改過的姓名與信箱。rush 原本不看它，`git log` 和 `git show` 的作者因此和官方 git 不同。原生執行的命令裡只有這兩個會印作者或提交者。

有 `.mailmap` 時交給官方 git，不原生套用。原生套用要重做對應規則、多個來源的合併和錯誤訊息，只對少數 repo 有用。規則由官方 git 2.54 的行為歸納：

- 會套用的格式是 `short`、`medium`、`full`、`fuller`，以及沒有指定格式時（含 `--stat`、`--name-only`、`-s`）。有 `.mailmap` 時交出去（`mailmap`）。`--oneline`、`%s`、`%an`、`%cn` 等不套用，仍由 rush 執行。`show <rev>:<path>` 不印姓名，也仍由 rush 執行。`%aN`、`%aE`、`%cN`、`%cE`、`--use-mailmap`、`--no-mailmap` 原本就交給官方 git。
- 看的是工作目錄最上層的檔案，在子資料夾執行時也一樣。linked worktree 看自己的那份。只在子資料夾，或已提交但工作目錄沒有時，不套用。
- bare repo 看 `HEAD:.mailmap`，不看資料夾裡的檔案。
- `.mailmap` 是 symlink 或無法讀取，或 bare repo 的 `HEAD:.mailmap` 不是 blob 時，官方 git 不論格式都印錯誤訊息，所以全部交出去，包括 `show HEAD:path`。
- 設定了 `mailmap.file` 或 `mailmap.blob` 時，`log` 和 `show` 全部交出去（`config-mailmap`），不看值。只寫名稱沒有值時，官方 git 會報錯。
- `log.mailmap` 不論是什麼值都交出去（`config-log`）。

沒有 `.mailmap` 的 repo 每次只多一次開檔。bare repo 多讀 `HEAD` 的 commit 和最上層的 tree。

### 無效的設定值（[#290](https://github.com/chrischeng-c4/rush/issues/290)）

官方 git 讀到它不認得的布林、數字、固定選項或顏色時會停止（狀態 128），有些字串設定不寫 `=` 時也一樣。rush 原本照常執行，`git add` 因此在官方 git 停止時寫了 index。清單和接受的值由官方 git 2.54 的行為歸納：對 `git help --config` 的每個名稱寫入無效值，再對 rush 原生執行的命令逐一執行。

- 讀設定檔時檢查清單內每個名稱的**每一個**值。有一個不接受，整個命令在任何效果之前交給官方 git（`config-value`）。同一個設定寫兩次、前面無效也一樣。
- 不區分命令。有些設定官方 git 只在部分命令檢查，rush 一律交出去；結果仍是官方 git 的結果，只是沒有省到時間。
- 清單在 [`src/git/values.rs`](../../src/git/values.rs)：`advice.*`、`core.*`、`diff.*` 等的布林值，`branch.autoSetupMerge`、`color.ui`、`core.autocrlf` 等另外接受幾個字的布林值，整數（`core.abbrev`、`core.compression`、`pack.*` 等），以及固定選項（`core.checkStat`、`push.default`、`diff.algorithm` 等）。
- 接受的寫法刻意比官方 git 窄。布林值只認 `true`、`false`、`yes`、`no`、`on`、`off`、`1`、`0` 和空值；`2` 或 `1k` 在 git 是 true，rush 交出去。整數只認十進位與 `k`、`m`、`g`，而且要放得進 git 的 `int`（大小類的設定可以更大）。`protocol.allow=never` 與 `transfer.credentialsInUrl=die` 是合法值，但會讓 git 拒絕某些 push，所以也交出去。
- `column.ui` 和 `column.<命令>` 沿用原本的檢查（`config-column`），`worktree add` 也檢查。
- `color.<命令>.<欄位>`（和舊名 `diff.color.<欄位>`）要是顏色：最多兩個顏色（名稱、`bright` 名稱、`normal`、`default`、`-1` 到 `255`、`#rgb`、`#rrggbb`），加上任意屬性（可加 `no`、`no-`）和 `reset`。顏色名稱不分大小寫，屬性只認小寫。不認得的欄位名稱官方 git 會忽略，rush 仍照顏色檢查。
- 要字串的設定不寫 `=`（例如 `[user] name`、`core.logAllRefUpdates`）時交出去。`add`、`diff` 等部分命令官方 git 不停，一樣交出去。
- `core.repositoryformatversion` 只接受不大於 1 的整數；`splitIndex.maxPercentChange` 只接受 0 到 100（超出時官方 git 印 `error:` 後繼續，也交出去）；`diff.colorMovedWS` 不接受尾逗號（`diff.wsErrorHighlight` 接受）；`core.commentChar`、`core.commentString`、`remote.<名稱>.push` 不能是空值。
- `diff.orderFile` 只要有設定就交出去：rush 不照它排序。
- 不檢查：其他字串與路徑的內容，以及 rush 原本就整組交出去的 `receive.fsck.*`。

### `status -sb` 的上游名稱（[#290](https://github.com/chrischeng-c4/rush/issues/290)）

官方 git 只在短名稱沒有其他意思時寫短名稱。例如有 tag `origin/main` 時，它寫 `remotes/origin/main`。

- 官方 git 只看排在上游前面的位置：`<短名稱>`、`refs/<短名稱>`、`refs/tags/<短名稱>`，上游在 `refs/remotes/` 時還有 `refs/heads/<短名稱>`。任何一個存在（含讀不懂的檔案），交給官方 git（`state`）。
- 還沒有 commit 的分支有上游時，官方 git 在上游後面寫 `[gone]`，交給官方 git。
- `branch.<名稱>.merge` 或 remote 名稱不是合法的 ref 名稱時也交出去。官方 git 寫 `[gone]`，但檔案系統可能把 `a//b` 打開成 `a/b`。
- `core.warnAmbiguousRefs=false` 時做同樣的檢查。

### `include` 與 `includeIf`（[#198](https://github.com/chrischeng-c4/rush/issues/198)）

設定裡只要有 `include` 或 `includeIf`，rush 原本整個交給官方 git。用 `includeIf` 依資料夾切換身分是很常見的設定，所以現在由 rush 自己展開。下列規則由官方 git 2.54 的行為歸納，沒有讀它的原始碼。

**展開。**

- `include.path` 在那一行原地展開，後面的值蓋過前面的值。條件不成立的 `includeIf` 不讀那個檔案。
- 相對路徑以「寫這一行的檔案」所在資料夾為準，用路徑的字面，不先解 symlink。`~/` 是 `HOME`。
- 不存在的檔案略過，`/dev/null` 沒有內容。
- 最多 10 層。
- 引入的內容和直接寫在設定檔裡一樣受全部的檢查：`core.hooksPath`、`url.*.insteadOf`、`diff.external`、`core.fsmonitor` 等照樣讓命令交給官方 git，無效的值也一樣。

**條件。** 只判斷 `gitdir:`、`gitdir/i:`、`onbranch:`。

- `gitdir` 比對 `.git` 資料夾（linked worktree 是 `.git/worktrees/<名稱>`，submodule 是 `.git/modules/<名稱>`），不是工作目錄。先比解開 symlink 的路徑；`.git` 是資料夾時，再比「`PWD` 所寫的路徑」加 `/.git`（`PWD` 要和工作目錄最上層是同一個資料夾）。bare repo 加的是 `/.`，只在最上層。
- 解 symlink 時保留原本的大小寫，和官方 git 相同。`gitdir/i` 只忽略 ASCII 的大小寫。沒有任何 Unicode 正規化。
- pattern 開頭的 `~/` 換成解開 symlink 的 `HOME`，`./` 換成「寫條件的檔案」解開 symlink 後的資料夾（這段只比字面）。其他不是 `/` 開頭的補 `**/`，結尾是 `/` 的補 `**`。
- `*` 與 `?` 不跨 `/`；`**` 只有在兩邊是 `/` 或字串邊界時才跨。
- `onbranch` 比對 `HEAD` 指向的分支名稱，結尾 `/` 補 `**`，不補 `**/`。detached HEAD 不成立。

**交給官方 git（`config-include`）：**

- `hasconfig:` 和其他不認得的條件。
- pattern 有 `[` 或 `\`。
- 路徑是 `%(prefix)/`、`~使用者`、`:(` 開頭、空的或沒有值。
- `HOME` 需要用到但沒有設定、是空的或是相對路徑；`gitdir` 的 `~/` 展開後含萬用字元。
- 引入的目標是資料夾、FIFO 等不是一般檔案的東西，或無法確認是否存在。
- 超過 10 層，或一次載入引入超過 100 個檔案。
- `onbranch` 時 `HEAD` 是 symlink、指向 `refs/heads/` 以外、內容不尋常，或分支本身又是 symref。
- 引入的檔案設定了 `core.worktree`、`core.bare`、`core.repositoryformatversion` 或 `extensions.*`。官方 git 找 repo 時不看引入的檔案。
- 本機 push 讀遠端 repo 的設定時遇到任何 `includeIf`。
- `worktree add` 遇到任何 `includeIf`。官方 git 會用新 worktree 的分支和 git 資料夾重新判斷條件。

submodule 是否有變更，要看它自己的設定，而且用命令自己的環境讀取（暫時賦值、`export` 的值）。`unset` 了決定設定檔位置的變數（`HOME`、`PWD`、`XDG_CONFIG_HOME`、`GIT_CONFIG_GLOBAL`、`GIT_CONFIG_SYSTEM`、`GIT_CONFIG_NOSYSTEM`），而 rush 啟動時有它，所有原生命令都交給官方 git（`git-env`）。`core.autocrlf`、`core.excludesFile`、`core.attributesFile`、`core.fileMode=false`、`status.*` 等出現在 submodule 的設定（含引入的檔案）時，整個命令交給官方 git。

引入的檔案無法讀取或格式錯誤時，和其他設定檔一樣交給官方 git（`config-file`）。

**成本。** 沒有 `include` 時不變。每個 `includeIf` 要判斷一次條件；只有成立的才多讀一個檔案。

### 系統設定（[#328](https://github.com/chrischeng-c4/rush/issues/328)）

已實作於 `src/shell.rs`（`Shell::git_program`）、`src/git/mod.rs`（`try_run_git_with_program`）與 `src/git/config.rs`（`resolve_system_config_plan`、`parse_nosystem`、`read_optional_regular_file`）。

**依據。** 規則由本機黑箱實測 Apple `/usr/bin/git`（2.54.0）與 Homebrew `/opt/homebrew/bin/git`（2.49.0）歸納，不讀官方原始碼：

- Apple 2.54.0 的 `git var GIT_CONFIG_SYSTEM` 是 `/etc/gitconfig`，但 `--show-origin` 顯示實際依序載入兩層：先讀開發工具內的 `<dev>/usr/share/git-core/gitconfig`（Apple 層），再讀主要系統層（預設 `/etc/gitconfig`）。
- 直接呼叫 Apple 內附的 `git` 執行檔時，Apple 層以呼叫路徑（含 symlink 所在位置）定位，測試可用合成暫存前綴比對，不必動實機設定。
- Homebrew 2.49.0 只讀 `/opt/homebrew/etc/gitconfig`（單層），把執行檔複製到其他位置仍讀 `/opt/homebrew/etc/gitconfig`，不能假設可重定位。

**來源。** 依該次命令實際會執行的 `git`（含顯式路徑、暫時或已改動的 `PATH`、管線、`--agent-prefix` 與 `$(git …)`）決定系統設定，不多啟動一次 `git`、`xcrun` 或 `xcode-select`，並透過 `EnvView.git_program` 由主 repo、submodule 與本機 `push`/`fetch` 的遠端設定共用：

- **Apple `/usr/bin/git`（僅 macOS）**：先讀 `<dev>/usr/share/git-core/gitconfig`，再讀主要系統層。`<dev>` 取 `DEVELOPER_DIR`（若為 `*.app` 會正規化為 `<app>/Contents/Developer` 再驗證）；未設或空字串時讀 `/var/db/xcode_select_link`（本機指向 Xcode 的 `Contents/Developer`）。只安裝 Command Line Tools 的 Mac 可能沒有這個連結。連結不存在、而且 `/Applications/Xcode.app` 也不存在時，和 Apple 的啟動程式一樣使用 `/Library/Developer/CommandLineTools`。連結不存在但有該 Xcode、連結懸空或無法確認選擇時，不臆測 CLT 或 Xcode，以 `config-file` 安全回退官方 git。Xcode 形態須同時具備合法 plist 檔頭（`<?xml` 或 `bplist00`）的 `Contents/Info.plist`、`Toolchains/XcodeDefault.xctoolchain` 目錄、`Platforms` 目錄與可執行一般檔案 `usr/bin/git`（另接受 `/Library/Developer/CommandLineTools`）；顯式 `DEVELOPER_DIR` 若位於 `/Applications` 或 `/Library/Developer` 下且從 `/` 到 `<dev>` 的每一層皆為實體目錄（無 `..` 與 symlink），直接確認而略過兩次 `canonicalize`；否則仍以 canonical 實際位置判斷是否位於 canonicalized `/Applications`／`/Library/Developer` 或與 `/var/db/xcode_select_link` 實際選取相符（絕不接受字面 `starts_with`，因此如 `/Applications/..` 越界路徑會被拒絕，但指向真實 Xcode 的別名仍可用）。Command Line Tools 只接受標準寫法：Apple 的啟動程式會拒絕指向它的別名或不同大小寫，所以這些寫法交給官方 git。canonicalize 失敗、假 `.app`、空 `Info.plist`、未確認路徑（含 `GIT_CONFIG_NOSYSTEM=1`）與非空 `SDKROOT` 一律在任何副作用前以 `git-env` 交給官方 git。
- **Linux `/usr/bin/git`**：不套用 macOS Xcode 規則（也不檢查 `DEVELOPER_DIR`／`SDKROOT`），維持只讀單層 `/etc/gitconfig`（並支援 `GIT_CONFIG_NOSYSTEM` 與 `GIT_CONFIG_SYSTEM`）。
- **合成 Apple 直接執行檔（僅 macOS debug build）**：只在 `RUSH_TEST_STANDARD_DIR` 指定該目錄且執行檔路徑符合 `<dev>/usr/bin/git`、並確認指向合法 `.app`/CLT Apple 直接執行檔時，才以呼叫位置讀取 `<dev>/usr/share/git-core/gitconfig`；release build 不啟用。
- **Homebrew `/opt/homebrew/bin/git`（與 `/usr/local/bin/git`）**：先以 `lstat` 確認 `<prefix>`、`<prefix>/bin`、`<prefix>/Cellar`、`<prefix>/Cellar/git` 皆為實體目錄（拒絕任何目錄 symlink 轉向，包含同時轉向 `P/bin -> Q/bin` 與 `P/Cellar -> Q/Cellar` 的雙重轉向），再以 `read_link` 確認 `<prefix>/bin/git` 指向 `../Cellar/git/<ver>/bin/git` 或 `<prefix>/Cellar/git/<ver>/bin/git`，並以 `lstat` 確認 `<ver>`、`<ver>/bin` 為實體目錄、`<ver>/bin/git` 為實體一般檔案且可執行（`access(X_OK)`），避免正常安裝上的兩次 `canonicalize`。若任一層為 symlink、非預期目標、目標為目錄、無執行權限、為複製執行檔或來源不明，一律在任何副作用前以 `config-file` 交給官方 git。

**覆寫。**

- `GIT_CONFIG_NOSYSTEM`：`1`、`true`、`yes`、`on`、`2`、`-1`（或任一不含前導零、可解析為非零且非 `i32::MIN` 之 `i32` 整數）跳過全部系統設定層（含 Apple 層與主要系統層）；空字串、`0`、`false`、`no`、`off` 不跳過。Git 會把前導零數字當八進位解析，並非全部都會失敗（`08`、`09`、`-09`、`0009` 實測 exit 128，但合法八進位如 `07` 可能成功）；另外 `-2147483648`（`i32::MIN`）在 Homebrew 2.49.0 為 exit 128、在 Apple 2.54.0 為 exit 0。rush 保守將所有前導零數字、`-2147483648` 與其他無效值以 `git-env` 交給官方 git。跳過系統設定時仍先驗證實際 Git 安裝來源與 Apple 的開發工具選擇，失敗時沿用相同回退原因。不開啟任何系統設定檔。僅 debug build 的 `RUSH_TEST_STANDARD_DIR` 測試替身在跳過設定時可使用未受辨識的執行檔；正式 Apple 與 Homebrew 路徑仍須通過驗證。
- `GIT_CONFIG_SYSTEM`：只替換主要系統層。對 macOS Apple git，即使 `GIT_CONFIG_SYSTEM` 是空字串或 `/dev/null`，仍保留 Apple 層（`<dev>/usr/share/git-core/gitconfig`）。若任何系統設定路徑（含 `GIT_CONFIG_SYSTEM`、內附層或預設層）包含 `..` 父目錄成分，因 Apple 2.54.0 與 Homebrew 2.49.0 會先以字面方式消去 `..`（即使前面是不存在的目錄、一般檔案或 symlink），rush 一律在任何效果前以 `config-file` 交給官方 git。
- 顯式 `GIT_CONFIG_SYSTEM` 或預設系統層指向不存在檔案或懸空 symlink 時不報錯；檔案無效、非 UTF-8、非一般檔案（目錄、FIFO 等）或不允許讀取時交給官方 git 以保留官方診斷。系統設定仍低於全域與 repo 設定，且讀入的 `insteadOf`、`pushInsteadOf`、`remote.*`、`color.*`、`core.*`、`diff.*` 與無效值皆沿用既有檢查規則。
- `DEVELOPER_DIR` 與 `SDKROOT` 在 macOS 上也加入 `EnvView::has_unset_config_env`：rush 啟動時有、之後在 shell 中被 `unset` 時交給官方 git。

**與 hook 的整合（[#331](https://github.com/chrischeng-c4/rush/issues/331)）。** 系統層（含引入檔案及命中的 `includeIf`）中的 `hook.*` 及 `core.hooksPath` 沿用原生寫入的既有回退規則。未命中的條件以及 `GIT_CONFIG_NOSYSTEM` 跳過的系統層不觸發 hook 回退；但本機 push 的遠端設定讀取仍遵守 #198，無法辨識 includeIf 條件時以 `config-include` 回退。以 `git add` 驗證條件未命中與跳過的系統層仍可原生寫入 index。以本機 bare repo 驗證 `push`，分別檢查 strict 回退前無 hook、無物件及 ref 寫入，正常回退與官方 Git 各執行一次並比較副作用。當 CI 使用 debug 測試目錄中的 Git 2.54.0 時，啟用系統層仍因安裝來源不明以 `config-file` 回退；驗證系統層命中、不命中的原生判斷需在已確認的 Apple Git 2.54.0 上執行。

**查找成本。**

- 非 `git` 命令不進入系統設定驗證。`GIT_CONFIG_NOSYSTEM` 跳過時只驗證執行檔來源，不開啟系統設定檔。
- 讀取系統設定檔以單次 `O_NONBLOCK | O_CLOEXEC` 開檔並檢查 `file_type().is_file()` 取代先 `exists()` 再讀，避免阻塞於 FIFO。缺檔由開檔錯誤判定，執行檔身分驗證仍有成本。
- 共用 repo 查找省去兩次結果完全相同的 `canonicalize`（`src/git/mod.rs`）。若 `PWD` 與已取得的 canonical cwd 位元組相同，原本判斷成功或失敗都會得到同一個路徑。若顯示用 Git 目錄與 canonical Git 目錄的位元組相同，原本兩個分支也都會得到同一個路徑。只在 `OsStr` 精確相等時走捷徑；不同拼法、symlink、無法確認的路徑仍走原有驗證。每次命令重新查找，未增加快取。

**效能量測（2026-12-30，macOS ARM64）。**

以 Rust/Cargo 1.99.1，在隔離的來源與 Cargo 目錄中使用 `cargoq build --release --locked --offline --jobs 1`。沿用 Cargo.toml 的 LTO、opt-level 3、codegen-units 1、panic unwind、strip 設定。比較 `0bffb8e41259b5c4d35c37e7955c79c0dccd3e60`（SHA-256 `38dc002bc0088bb90cbb8e48131c4d846162ea41d0ecdf56e3bbb23f9a2c62b9`）和只加上述兩項等位元組捷徑的診斷版（SHA-256 `1435c3ca66c3788553e84d444e3e30a70adfdfa7d1dcbc5410a27e718d3b8888`）。兩者由同一隔離來源目錄建置，沒有其他程式差異。

重現方式為建立一個臨時 Git repo（`git init --template= -q -b main`，以假身分提交一個檔案）。用隔離的 HOME、XDG、TMPDIR、daemon、trash 與 `GIT_CONFIG_GLOBAL=/dev/null`，依每組切換 PATH（Apple 2.54.0 或 Homebrew 2.49.0）及表中系統設定。每次啟動 release rush 執行 `-c 'git rev-parse HEAD; …'`，同一個程序連做 50 次。先確認 strict 與正常輸出均等官方 Git，且兩版原生。每組做 20 個配對區塊（每版每區塊 5 個新程序，合計每版 5,000 次 Git 呼叫），隨機平衡 10 個 AB、10 個 BA。Apple 複測改為 40 個配對區塊（20 AB、20 BA，每版 10,000 次呼叫），其餘相同。以 `RUSAGE_CHILDREN` 計算 CPU 時間，以 monotonic clock 計算經過時間。每區塊確認 1 分鐘負載小於 20，逐次驗證輸出及退出碼。以下為每次 Git 呼叫平均值，CPU 差的 95% 配對 bootstrap 信賴區間（10,000 次重抽樣），吞吐量依實際經過時間換算。

| 路徑／設定 | CPU 原→新（µs） | CPU 差 95% CI（µs） | elapsed 原→新（µs） | 呼叫/秒 原→新 |
| --- | ---: | ---: | ---: | ---: |
| Homebrew `GIT_CONFIG_SYSTEM=/dev/null` | 283.31 → 258.55 | −41.77 至 −7.54 | 343.11 → 323.50 | 2915 → 3091 |
| Homebrew `GIT_CONFIG_NOSYSTEM=1` | 289.14 → 247.73 | −62.68 至 −20.17 | 349.94 → 310.14 | 2858 → 3224 |
| Apple 內附（主要層 `/dev/null`，低載複測） | 276.76 → 257.20 | −24.19 至 −15.11 | 315.50 → 296.98 | 3170 → 3367 |
| Apple `GIT_CONFIG_NOSYSTEM=1`（低載複測） | 260.87 → 240.04 | −24.99 至 −16.64 | 299.51 → 279.85 | 3339 → 3573 |

Homebrew 負載 5.10–8.22，Apple 複測 7.92–8.27。Apple 首輪在負載 8.12–14.67 時 CPU 區間跨零。低載複測才確認收益。上述每次 CPU 約少 7–14%。

每個新程序只執行一次 `git rev-parse HEAD` 的比較另行做兩輪，每組每版 400 次程序（20 配對區塊、每版每區塊 20 次、AB/BA 各半）。第一輪負載 15.10–19.93，表中依序的 CPU 差為 −53.29、+89.91、+42.30、−11.21、−57.86、−7.87µs，只有 Apple NOSYSTEM 的區間排除零。實際經過時間方向不一。低載複測（7.17–7.84）的結果如下。

| 路徑／設定 | CPU 原→新（µs） | CPU 差 95% CI（µs） | elapsed 原→新（µs） | 呼叫/秒 原→新 |
| --- | ---: | ---: | ---: | ---: |
| Homebrew 明示臨時缺檔 | 3296.93 → 3278.02 | −71.82 至 +35.75 | 4727.78 → 4697.45 | 212 → 213 |
| Homebrew `/dev/null` | 3406.75 → 3367.39 | −85.70 至 +9.03 | 4931.75 → 4885.89 | 203 → 205 |
| Homebrew NOSYSTEM | 3254.31 → 3282.94 | −21.68 至 +78.43 | 4703.96 → 4753.29 | 213 → 210 |
| Apple 內附 | 3251.99 → 3244.41 | −61.28 至 +44.81 | 4652.65 → 4627.51 | 215 → 216 |
| Apple NOSYSTEM | 3274.65 → 3265.88 | −62.69 至 +40.53 | 4712.77 → 4671.62 | 212 → 214 |
| 非 Git（`:`） | 2951.72 → 2889.03 | −102.59 至 −25.39 | 4402.38 → 4293.73 | 227 → 233 |

低載複測的 Git CPU 與 elapsed 信賴區間均跨零。非 Git 負控制也出現差異，因此不能從新程序的結果析出兩個 Git 路徑捷徑的收益。真實 Homebrew 預設檔與 Apple 內附檔存在。Apple 的主要層 `/etc/gitconfig` 缺檔。Homebrew 明示缺檔是以不存在的臨時檔案覆寫主要層，與 `/dev/null` 或 NOSYSTEM 不同，也不代表實機的預設檔不存在。未改動任何系統設定。

**回退原因。** 沿用既有原因名稱（不新增原因）：

- `git-env`：`GIT_CONFIG_NOSYSTEM` 為無效值、`GIT_CONFIG_SYSTEM` 或 `DEVELOPER_DIR` 為相對路徑、`/usr/bin/git` 搭配無效 `DEVELOPER_DIR` 或非空 `SDKROOT`，或 rush 啟動時有、之後在 shell 中被 `unset` 的相關環境變數。
- `config-file`：無法確認 `git` 安裝來源或開發工具路徑、系統設定檔不允許讀取（權限不足、symlink 迴圈等）、非一般檔案（目錄、FIFO 等）、非 UTF-8 或語法錯誤。
- 系統設定檔內容本身觸發的條件（`insteadOf`、`pushInsteadOf`、`color.*`、`diff.*`、`core.*`、無效值等）沿用既有的 `config-*` 與 `state` 回退原因，並在任何寫入或輸出副作用前交給官方 git。

**限制與待驗證項目。**

- 已補上 `git::config::tests::system_config_no_system_files_exist_stays_native`，以暫存路徑驗證 Homebrew（缺少 `<prefix>/etc/gitconfig`）、Apple（缺少內附與主要系統設定檔）及 Linux `/usr/bin/git`（缺少主要系統設定檔）在沒有任何系統設定檔時皆維持原生並正確載入全域／repo 設定。
- **與 `main`（`6ccdee5`）的 release 基準比較（2026-12-31，macOS ARM64，沙盒內，`4370670`）：** 改為 `lstat` 檢查（Homebrew 零次 `canonicalize`、Apple 實體目錄鏈零次 `canonicalize`）後，以 30 組 AB/BA 交錯配對、每組每版 5 個程序 × 每程序 50 次 `git rev-parse HEAD`（每版每列 7,500 次呼叫）、隔離 `HOME`/`XDG_CONFIG_HOME`/`TMPDIR`/`RUSH_TRASH_DIR`/`RUSH_DAEMON_DIR`、`GIT_CONFIG_GLOBAL=/dev/null`、`RUSH_TOOL_STRICT=1`、Apple 明確指定 `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`，10,000 次配對 bootstrap 95% 信賴區間。
  - **Canonical `PWD`（`/private/var/...`，命中 `src/git/mod.rs` 等位元組捷徑）：**
    - Homebrew `NOSYSTEM=1`：CPU `262.04 → 241.86 µs`（配對差 `-20.18 [-27.18, -14.35]`），elapsed `292.08 → 271.51 µs`，`3424 → 3683` 次/秒（負載 `5.90→5.74`）。
    - Homebrew `SYSTEM=/dev/null`：CPU `245.82 → 234.35 µs`（配對差 `-11.47 [-14.37, -8.49]`），elapsed `277.39 → 264.73 µs`，`3605 → 3777` 次/秒（負載 `5.74→5.74`）。
    - Apple `NOSYSTEM=1`：CPU `246.29 → 286.68 µs`（配對差 `+40.40 [+36.27, +45.12]`），elapsed `276.22 → 326.20 µs`，`3620 → 3066` 次/秒（負載 `5.74→6.25`）。
    - Apple `SYSTEM=/dev/null`（仍讀內附層）：CPU `255.67 → 314.75 µs`（配對差 `+59.08 [+55.67, +62.73]`），elapsed `286.47 → 346.22 µs`，`3491 → 2888` 次/秒（負載 `6.25→6.55`）。
    - 非 Git 對照 `:`：CPU `60.70 → 60.52 µs`（配對差 `-0.18 [-1.18, +0.84]`），elapsed `89.04 → 89.44 µs`，`11232 → 11181` 次/秒（負載 `6.55→7.78`）。
  - **Raw `PWD`（`/var/...`，未命中 `src/git/mod.rs` 等位元組捷徑）：**
    - Homebrew `NOSYSTEM=1`：CPU `243.90 → 267.31 µs`（配對差 `+23.41 [+21.49, +25.37]`），elapsed `272.40 → 294.03 µs`，`3671 → 3401` 次/秒（負載 `6.50→6.94`）。
    - Homebrew `SYSTEM=/dev/null`：CPU `246.94 → 268.47 µs`（配對差 `+21.53 [+19.93, +23.20]`），elapsed `274.95 → 296.31 µs`，`3637 → 3375` 次/秒（負載 `6.94→6.54`）。
    - Apple `NOSYSTEM=1`：CPU `245.02 → 314.44 µs`（配對差 `+69.42 [+68.31, +70.62]`），elapsed `272.82 → 342.25 µs`，`3665 → 2922` 次/秒（負載 `6.54→6.18`）。
    - Apple `SYSTEM=/dev/null`（仍讀內附層）：CPU `246.85 → 338.03 µs`（配對差 `+91.19 [+89.08, +93.38]`），elapsed `274.67 → 366.69 µs`，`3641 → 2727` 次/秒（負載 `6.18→5.84`）。
  - 前次 PR（`c41aeb1`）報告 `+6–7 µs` 而審查重測較大，主因是 `src/git/mod.rs` 的等位元組捷徑只在 canonical `PWD` 下生效並抵消約 20+ µs，且沙盒內基準（~250 µs）高於沙盒外（~175 µs）。Apple 路徑剩餘增量主要來自 `Info.plist` 檔頭讀取（~20.7 µs）、`access(X_OK)`（~11.0 µs）、`stat` 與 `lstat` 檢查，以及讀取內附層設定（~17.8 µs）。所有量測均在沙盒內執行，需交由維護者決定是否接受 Apple 路徑的驗證成本。
- 先前獨立審查量測 `96ff84d8bc9e5b0e759a4beba2ab5599a26e75a0`（#331）至 `0bffb8e` 時，四種同原生路徑（Homebrew /dev/null、Homebrew NOSYSTEM、Apple 內附、Apple NOSYSTEM）每個新程序的 CPU 分別增加 59.66、71.15、97.27、77.57µs，同一程序 50 次 Git 的每次 CPU 分別增加 37.77、39.34、63.47、42.27µs；上述 `7139141`／`a3eef63` 的等位元組捷徑已將多呼叫增量縮至個位數微秒。
- `/usr/bin/git` 與已確認的 Homebrew Cellar 安裝以外的 `git` 執行檔一律回退官方 git。
- 非空 `SDKROOT`、非 `.app`/CLT 形態的 `DEVELOPER_DIR`、無效的 `xcode_select_link`，以及沒有該連結但有 `/Applications/Xcode.app` 時，不呼叫 `xcrun`，一律回退官方 git。
- 標準路徑與安裝來源辨識仰賴路徑、symlink 結構與 bundle 形態啟發式檢查，不會執行也不會以簽章驗證每個二進位檔，因此不保證能分辨所有放在標準路徑上的包裝程式或替換執行檔。
- 非原生命令仍透過 `PATH` 直接執行外部 `git`。

### 命令替換裡的單一命令（[#222](https://github.com/chrischeng-c4/rush/issues/222)）

`x=$(git rev-parse HEAD)` 這種只有一個命令的替換走捷徑：shell 直接啟動它，不另外 fork 子 shell。捷徑原本把原生工具整個關掉，所以 git 一律啟動官方版本。現在捷徑裡的 git 和直接執行時走同一段程式：guard、找 `git`、原生執行、`RUSH_TOOL_STRICT`、交給官方 git 的紀錄。`command git …` 也是。原生 git 在 shell 行程裡執行。輸出超過管線容量、有錯誤訊息，或重導讓 stdout 離開替換時，由另一個子行程寫入：寫到沒有人讀的管線只結束子行程，不結束 shell。

只有讀取類命令可以原生執行：`rev-parse`、`ls-files`、`ls-tree`、`branch`（只有列出的形式）、`status`、`show`、`diff`、`log`、`grep`。`status` 會像直接執行時一樣更新 index。

寫入類命令（`add`、`push`、`worktree`）在捷徑裡維持原本的做法，執行官方 git 一次，紀錄的原因是 `substitution`；暫停中的寫入仍是 `paused`（`worktree remove` 記為 `substitution`）。`RUSH_TOOL_STRICT` 下不啟動官方 git，所以不套用這個限制：和直接執行時一樣，有原生寫法的照常原生執行（`set -u` 或多命令的 `$( )` 本來就這樣），沒有的回傳 125。

`set -u`、`set -x` 時不走捷徑，替換在子 shell 執行：`$(git …)` 照常原生，`$(command git …)` 仍執行官方 git，也不計數。

暫時的 `PATH=… git` 由那個 `PATH` 找 `git`，所以使用者自己的 `git` 包裝程式照常執行。

## 風險

- **`git diff` 與 `git log` 的輸出很細**：`diff` 受 `diff.*` 設定、`.gitattributes`（textconv、diff driver）、rename 偵測、`--stat` 寬度（非終端機時的預設寬度）影響。`log` 受 `--pretty`、`--format` 的占位符、日期格式、`log.decorate`、`log.showSignature` 影響。只要有一個設定沒有被考慮，輸出就不同。
- **設定（config）**：`~/.gitconfig`、repo 的 `.git/config`、[`include`](#include-與-includeif198)、環境變數（`GIT_*`）都會改變結果。接手前要列出影響的設定；遇到不在清單中的設定，交給 `git`。
- **屬性（attributes）**：`status` 與 `diff` 會讀 `.gitattributes`，影響 eol 轉換與 textconv。
- **hooks 與外部程式**：`core.fsmonitor` 會在 `status` 時啟動外部程式；`diff.external` 會執行外部 diff。遇到這些設定，交給 `git`。
- **index 的寫入**：`status` 會嘗試更新 index；與其他 `git` 程序的 lock 互動要與 `git` 相同。
- **pager**：非終端機時沒有 pager，但 `core.pager`、`PAGER` 設定要確認。
- **signing**：`log --show-signature` 會呼叫 gpg。無法證明結果相同時，交給 `git`。

## `--stat` 的長條與預設縮寫長度（[#195](https://github.com/chrischeng-c4/rush/issues/195)）

規則由 Apple git 2.54 的輸出推得（不讀官方原始碼），由 `tests/git_read_parity.rs` 和官方 git 交叉比對。

**長條。** 圖寬是 `80 − 最長檔名 − 最大變更數的位數 − 6`。最大變更數不超過圖寬時，一個 `+` 或 `-` 代表一行。超過時：

- n 行的長度是 `1 + n × (圖寬 − 1) ÷ 最大變更數`（捨去小數）；0 行沒有長條。
- 先算整列的長度，再算新增與刪除中較少的一邊（相等時算刪除），另一邊是剩下的長度。
- 兩邊都有變更時，整列至少 2 格。

**縮寫長度。** 沒有設定 `core.abbrev` 時，長度是物件數的二進位位數除以 2（進位），最少 7。物件數是各 pack 的總和；散裝物件不計（實測到 `objects/17/` 有 4,096 個檔案，長度不變）。例如 16,383 個物件是 7，16,384 個是 8。縮寫不唯一時再加長。

**已知差異。** rush 不看 `COLUMNS`，固定以 80 欄計算；有 multi-pack-index 而且各 pack 有重複物件時，官方不重複計算，rush 會（[#214](https://github.com/chrischeng-c4/rush/issues/214)）。長條依 rush 算出的行數畫，行數本身有時和官方不同（[#213](https://github.com/chrischeng-c4/rush/issues/213)）。

## 工作區變更判斷（[#189](https://github.com/chrischeng-c4/rush/issues/189)）

`status`、`diff`、`switch`、`checkout`、`worktree remove`、`worktree add` 的 APFS 來源共用同一個判斷（`GitIndex::stat_proves_clean`）。其中 `switch`、`checkout`、`worktree remove` 目前[暫時交給官方 git](015-git-writes-and-network.md#暫時交給官方-git194)。只有下列條件全部成立，才只憑 stat 認定檔案沒變，否則讀內容比對：

- 大小、mtime、ctime（秒與 nsec）、ino、uid、gid 和 index 記錄的相同。
- mtime 不是 0，且 mtime 與 ctime 的 nsec 不全是 0（只記整秒的檔案系統）。
- 大小為 0 時，記錄的內容是空 blob。官方 git 用大小 0 標記必須比內容的項目。
- 不是 racy 項目。

**racy 的定義**：符合任一項即是：檔案 mtime 的秒數不早於（`>=`）index 檔 mtime 的秒數；檔案的 ctime 以 (秒, nsec) 比較，不早於 index 檔的 mtime；不知道 index 的時間。mtime 只能比到秒，因為官方 git 就是如此（2.49 與 Apple 2.54 實測）：檔案在寫入後、取 stat 前被改寫時，stat 會全部相符，官方 git 靠「與 index 同一秒」讀出這個修改，比得更細會讓 `switch` 蓋掉它。ctime 是 rush 多做的檢查。rush 改寫 index 前，把內容已改的 racy 項目大小記為 0。

**交給官方 git 的設定**：`core.trustctime=false`、`core.checkStat` 不是 `default`（含 `minimal`），包括子模組自己的設定。這些設定讓官方 git 少比一些 stat 欄位，只有它能給出相同的結果。

**和官方 git 的差異**：官方 git 比較 mtime、ctime 通常都只到秒，rush 的 stat 比對到 nsec。`git add` 之後同一秒內改成相同大小、再還原 mtime，官方 git 顯示乾淨，rush 顯示 ` M`。`switch`、`checkout` 遇到這種情況時，rush 交給官方 git，由官方 git 決定，它可能蓋掉這個修改，和直接使用官方 git 的結果相同。

### `status` 更新 index（[#204](https://github.com/chrischeng-c4/rush/issues/204)）

racy 項目每次都要讀內容，直到 index 有較新的時間。所以原生 `status` 和官方 git 一樣，在輸出前順便寫回 index。規則由 Apple git 2.54 的行為推得，不讀官方原始碼。

**何時寫。** 符合任一項：內容相同但 stat 和記錄不同；有 racy 項目，而且寫入後就不再是 racy（mtime 在未來的檔案不算，否則每次都會寫）。沒有就不碰鎖。

**寫什麼。** 只在原檔的位元組上修改，所以版本、路徑和擴充都原樣保留（`UNTR` 例外，見下）：

- 內容相同的項目：記錄讀取內容之前取得的 stat。
- 內容已改的 racy 項目，而且 stat 只比到秒時看不出修改：大小記為 0，之後一定會比對內容。同一秒內 `chmod` 的檔案也會記為 0，官方 git 不會；兩者的輸出相同。
- 最後的 checksum 重算；原本全是 0（`index.skipHash`）就維持 0。

**不寫，照常輸出：**

- `GIT_OPTIONAL_LOCKS` 是 `0`、`false`、`no`、`off` 或空字串。`--no-optional-locks` 整個命令交給官方 git。
- 拿不到 `index.lock`，或拿到鎖時 index 已經不是讀取的那個檔案。
- 原檔的 checksum 不正確。重算會把損壞的內容變成看似正確。
- 剛讀過內容的檔案，mtime 或 ctime 不早於「開始檢查的那一秒」，而且 mtime 早於新 index 的那一秒。它可能在讀取後同一秒內又被改寫，而新的 index 會讓官方 git 以為它沒變。下一次 `status` 會再寫。看到時已修改、但 index 記錄的 ctime 不早於「開始檢查的那一秒」的 racy 項目也一樣：它可能在同一秒內改回原來的大小。拿鎖之前就能確定不寫時，不拿鎖。官方 git 沒有檢查 ctime 這部分，所以改寫後還原 mtime 的檔案，rush 比它保守。
- 檔案系統的時間和系統時鐘不同秒。

**需要寫時整個交給官方 git：** 有 `post-index-change` hook、設定了 `core.hooksPath` 或任何 `hook.*`（[#331](https://github.com/chrischeng-c4/rush/issues/331)）、設定了 `core.sharedRepository`、index 是 symlink，或 index 有 untracked cache（`UNTR`）。`UNTR` 記錄資料夾的時間，也受「同一秒」影響；只給 index 較新的時間，官方 git 會漏掉未追蹤檔案的改名。`.git` 不能寫入時（例如 sandbox），官方 git 也寫不了，所以不交給它，只照常輸出。

官方 git 只比到秒。只有 rush 看得到的差異（奈秒，或 ctime 不早於 index）官方不會寫，所以這時不交給它，只照常輸出；否則每次都會執行兩遍。

`GIT_OPTIONAL_LOCKS` 是其他值時也交給它。

寫入用 `index.lock` 再改名，不會留下寫到一半的 index。持有鎖的期間擋下 signal，避免留下鎖；SIGKILL 擋不下。其他寫入的處理見 [015](015-git-writes-and-network.md)（#197）。

**和官方 git 的其他差異：**

- 原生 `diff` 和子模組自己的 index 不寫；但比對工作目錄的 `diff`（`git diff`、`git diff <rev>`）在設定了任何 `hook.*` 或有可執行的 `post-index-change` hook 檔案時交給官方 git（原因 `hook`），設定了 `core.hooksPath` 時也交給官方 git（原因 `config-hooks-path`），即使 `GIT_OPTIONAL_LOCKS=0` 也一樣，因為官方 git 2.54.0 的這類 `diff` 會 refresh stat-dirty 的 index 並觸發 `post-index-change` 一次。純讀取、`diff --cached`（`--staged`）與兩個 rev 的 tree diff 不受影響。
- `index.skipHash`、`core.splitIndex`、`core.untrackedCache`、`feature.manyFiles` 剛設定、index 還沒轉換時，官方 git 會在寫入時轉換，rush 維持原來的格式。

和官方相同的限制：`status` 執行時，已修改的 racy 檔案剛好被移走、之後又移回來，官方 git 會看不到那個修改；rush 看得到。
