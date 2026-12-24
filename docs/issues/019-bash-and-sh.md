# 019 bash 與 sh

- 已實作 [sh、bash、zsh shim 路由](../../src/agent.rs)與[多方言測試](../../tests/multi_agent_shims.rs)。Claude Code 外層 login zsh 和內層 prefix 的重複回退另見 [020](020-claude-prefix-fallbacks.md)。
- 優先級：P1
- 依賴：001（量出 bash 與 sh 的形式）、011（agent 模式先與 zsh 結果相同）、003a 至 003e（zsh 的工作先完成；共用的 parser 與展開規則先做）

## 目標

rush 替換 agent 的 zsh、bash 與 sh（2026-12-13，使用者決定）。本議題在階段 2，接在 zsh 的工作（003a 至 003e）之後。

## 問題

事實（2026-12-13，本機檢查，rush:console 提供）：

- Claude Code 的 Bash tool 名字叫 Bash，但它執行的是使用者的 shell。本機 `SHELL` 是 `/bin/zsh`，`~/.claude/shell-snapshots` 的 35 份 snapshot 都是 zsh snapshot。所以本機的參照是 zsh；使用者的 shell 是 bash 時，參照是 bash。
- `src/agent.rs` 的 `zsh_path` 對名稱為 `snapshot-bash-` 的 snapshot 選擇 `bash`，但只為了把命令交給它（hand over）。
- 由 rush 自己執行的呼叫：`run` 對所有呼叫設定 `sh.opts.zsh = true`，不看 shell 的種類。也就是說，bash 的呼叫會用 zsh 的語意執行，沒有被比對過。
- agent 直接啟動 `bash`（1,034 次）與 `sh`（787 次），合計約 0.4%（占 408,291 個命令，2026-12-13）。
- hook 與 status line 用 `/bin/sh -c`。次數與 CPU **未量測**。

## 範圍

1. **rush 自己選擇規則**：由 invocation 決定使用 zsh、bash 或 sh 的規則，不需要任何設定。
2. **已知差異**，每項先量，再接手（並與該 shell 比對）或回退：
   - 未加引號的變數的 word splitting；
   - glob 沒有符合時的行為（zsh 的部分由 011 處理）；
   - 陣列的第一個索引（bash 從 0 開始，zsh 從 1 開始）；
   - pipeline 的最後一段；
   - `echo` 的跳脫字元；
   - `read`；
   - `PIPESTATUS`（bash）與 zsh 的 `pipestatus`。
3. **`bash -c '...'`、`sh -c '...'`**：agent 直接啟動的形式。只接手被證明的形式。
4. **script 檔**：開頭是 `#!/bin/bash` 或 `#!/bin/sh` 的檔案。
5. **hooks 與 status line**：`/bin/sh -c`。先量次數與 CPU（同 003e 的做法），再決定。
6. **比對的參照**：是該呼叫實際會用的 bash。macOS 的 `/bin/bash` 是 3.2；Homebrew 可能有較新的 bash。測試對 zsh、bash、sh 三個 shell 各比對。

## 2026-12-13 的行為與修正

- 原本 `run` 對所有 agent 呼叫設定 `sh.opts.zsh = true`。bash 呼叫可能得到 zsh 的結果，而且沒有錯誤訊息。
- [011](011-agent-mode-differs-from-zsh.md) 第 6 點已將 prefix 的 `snapshot-bash-` 呼叫交給 bash。shell shim 則依入口名稱選擇方言，無法確認相容時保留原 shell。

## Claude Code 的請求使用 bash 的規則

GitHub [#288](https://github.com/chrischeng-c4/rush/issues/288)。以前只有名稱含 `snapshot-bash-` 的請求用 bash 的規則。沒有 snapshot 的請求即使 `SHELL` 是 bash，也用 zsh 的規則執行，例如 `$v` 不分詞，而且沒有訊息。

| 請求的 snapshot | 使用的規則 |
|---|---|
| `snapshot-bash-…` | bash。整個請求交給 bash，和以前相同，因為 rush 不讀 bash snapshot 的 alias 和函式 |
| 其他 snapshot | zsh |
| 沒有 | `SHELL` 的檔名是 `bash` 時用 bash，否則用 zsh |

**沒有 snapshot 的 bash 請求由誰執行（維護者 2026-12-24 決定）。** rush 能確認結果相同的命令由 rush 執行，所以刪除工作區外的檔案仍移到垃圾桶。其他命令交給 bash。這時 rush 不能在執行時檢查，所以工作區外的刪除和執行時才知道目標的刪除會被拒絕，狀態 126。

rush 只執行確認過和 bash 相同的形式，其他交給 bash。內建命令採用允許清單（`src/agent.rs` 的 `check_request_cmd`），不在清單上的內建命令或選項一律交給 bash：

| 內建命令 | rush 執行的形式 |
|---|---|
| `:`、`true`、`false`、`.`、`source` | 所有形式（source 的檔案另外檢查） |
| `echo` | 沒有 `\u`、`\U` |
| `printf` | 格式寫在命令裡、沒有選項（`--` 除外），轉換是 `%s %d %i %o %u %x %X %f %e %g %c %b %%` |
| `test`、`[` | 沒有 `-v`、`-R`，也沒有單元運算子 `-o` |
| `pwd`、`cd` | 選項只有 `-P`、`-L`；`cd` 最多一個目錄 |
| `exit`、`return`、`break`、`continue`、`shift` | 沒有參數，或一個數字或變數；`return` 在函式內，`break`、`continue` 在迴圈內 |
| `export`、`readonly` | 至少一個參數，沒有選項和 `+=` |
| `unset` | 名稱、`-v`、`-f`；命令同時定義函式時只接受 `-v` |
| `set` | `--` 開頭，或只改 `pipefail` |
| `trap` | 動作加上 `EXIT`、`HUP`、`INT`、`QUIT`、`TERM`、`PIPE` |
| `wait`、`kill`、`umask` | `wait` 不帶選項；`kill` 的 signal 用數字或 `HUP`、`INT`、`TERM`、`KILL`；`umask` 不帶參數或一個八進位值 |
| `command` | `command -v`，或不帶選項 |

展開形式另外交給 bash 的：`$[…]`；賦值或單字裡的 `:~`、`=~`；`~+`、`~-`、`~使用者`；`${X?…}`、`${X:?…}`、`${!#}`、`$OLDPWD`、`$"…"`。命令名稱是變數而且不是路徑（例如 `$c`）、變數設定後面是特殊的內建命令（例如 `D=1 :`），以及環境裡有 `BASH_ENV`、`SHELLOPTS`、`BASHOPTS`、`POSIXLY_CORRECT` 或 bash 匯出的函式時，也交給 bash。

和 bash 一樣，`IFS` 預設是空白、tab 和換行；C locale 的長度、子字串、`#`、`##`、`%`、`%%` 和 `/` 取代都以位元組為單位。`cd` 的目錄不是固定文字時交給 bash。`SHELL` 指到不存在的 bash 時改用 `/bin/bash`。前置的 `cd` 見下一節。

### 前置 `cd` 與刪除

Claude Code 的請求可以在 `eval` 前面帶 `cd <目錄> &&`。rush 自己執行時，執行期的 guard 看實際目錄，所以沒有問題。交給 bash 或 zsh 時 rush 不能再檢查或改用垃圾桶，所以事先判斷：

- guard 先照原目錄判斷一次（和以前相同），再照 `cd` 之後的目錄判斷一次，取較嚴的結果。
- `cd` 之後的目錄要**確定**才算：目標是固定文字，而且是絕對路徑、`.`、`..`、`./`、`../` 開頭，或在沒有 `CDPATH` 時的其他名稱；`PWD` 沒有設定或就是目前目錄的實際路徑；路徑上沒有 symlink；前置敘述沒有設定 `CDPATH` 或 `PWD`；zsh 的 `.zshenv` 與 bash 的啟動設定不會改變 `cd`；snapshot 的每一行頂層敘述都是 Claude Code 會寫出的形式，而且沒有重新定義 `cd`、`rm` 等名稱。
- 不確定時，所有刪除都拒絕。
- 只有一種情形不照原目錄判斷：`cd` 往下進工作區的子目錄，命令只有 `rm`、`rmdir`、`unlink`、`echo` 之類，而且每個刪除目標解析 symlink 後都是工作區裡的檔案（不是目錄，不在 `.git` 裡）。
- rush 自己執行的請求，遇到 `CDPATH` 或帶 symlink 的 `PWD` 而無法確定目錄時，改交給 bash，因為 rush 的 `cd` 不搜尋 `CDPATH`。

下表是實際量到的結果（2026-12-25，`main` 是 `5c4b17f`，debug 版，`rm` 是替身程式）。「工作區」指請求開始時的 Git 工作區，刪除目標的「內、外」以它為準，相對路徑從 `cd` 之後的目錄寫起。粗體是和 `main` 不同的格子，寫成「`main` → 現在」。`zsh` shim 和 zsh snapshot 走同一套判斷。

| 前置 `cd` | 刪除目標 | rush 能執行（`rm`） | 交給 bash（`set -e; rm`） | zsh snapshot 交給 zsh |
|---|---|---|---|---|
| 無 | 內，相對 | 直接刪除 | 直接刪除 | 直接刪除 |
| 無 | 內，絕對 | 直接刪除 | 直接刪除 | 直接刪除 |
| 無 | 外，相對 | 垃圾桶 | **垃圾桶 → 拒絕** | 拒絕 |
| 無 | 外，絕對 | 垃圾桶 | **垃圾桶 → 拒絕** | 拒絕 |
| 子目錄 | 內，相對 | 直接刪除 | 直接刪除 | **拒絕 → 直接刪除**（只有檔案） |
| 子目錄 | 內，絕對 | 直接刪除 | 直接刪除 | 直接刪除 |
| 子目錄 | 外，相對 | 垃圾桶 | **垃圾桶 → 拒絕** | 拒絕 |
| 子目錄 | 外，絕對 | 垃圾桶 | **垃圾桶 → 拒絕** | 拒絕 |
| 工作區外 | 內，相對 | 垃圾桶 | **垃圾桶 → 拒絕** | **直接刪除 → 拒絕** |
| 工作區外 | 內，絕對 | 垃圾桶 | **垃圾桶 → 拒絕** | **直接刪除 → 拒絕** |
| 工作區外 | 外，相對 | 垃圾桶 | **垃圾桶 → 拒絕** | 拒絕 |
| 工作區外 | 外，絕對 | 垃圾桶 | **垃圾桶 → 拒絕** | 拒絕 |
| 不確定（`cd -`） | 內，相對 | **沒有刪除（1） → 拒絕** | **沒有刪除（1） → 拒絕** | 拒絕 |
| 不確定（`cd -`） | 內，絕對 | **直接刪除 → 拒絕** | **直接刪除 → 拒絕** | **直接刪除 → 拒絕** |
| 不確定（`cd -`） | 外，相對 | **沒有刪除（1） → 拒絕** | **沒有刪除（1） → 拒絕** | 拒絕 |
| 不確定（`cd -`） | 外，絕對 | **垃圾桶 → 拒絕** | **垃圾桶 → 拒絕** | 拒絕 |

上表的「不確定（`cd -`）」列是 `OLDPWD` 無效時的結果。其他情形（`sub` 是工作區的子目錄）：

| 前置 `cd` | 刪除目標 | rush 能執行（`rm`） | 交給 bash（`set -e; rm`） | zsh snapshot 交給 zsh |
|---|---|---|---|---|
| 另一個 Git repo | 那裡的檔案 | 直接刪除 | **直接刪除 → 拒絕** | **直接刪除 → 拒絕** |
| 另一個 Git repo | 原工作區的檔案（絕對） | 垃圾桶 | **垃圾桶 → 拒絕** | **直接刪除 → 拒絕** |
| 另一個 Git repo | 那個 repo 的檔案（絕對） | 直接刪除 | **直接刪除 → 拒絕** | 拒絕 |
| 經過 symlink | 新目錄或原工作區的檔案 | 直接刪除 | **直接刪除 → 拒絕** | **直接刪除 → 拒絕** |
| 經過 symlink | 另一個 repo 的檔案（絕對） | 垃圾桶 | **垃圾桶 → 拒絕** | 拒絕 |
| `PWD` 帶 symlink | 任何檔案 | **直接刪除 → 拒絕** | **直接刪除 → 拒絕** | **直接刪除 → 拒絕** |
| `CDPATH` 下的名稱（含 `.` 開頭） | 新目錄或原工作區的檔案 | **直接刪除 → 拒絕** | **直接刪除 → 拒絕** | **直接刪除 → 拒絕** |
| `cd -`（`OLDPWD` 有效） | 新目錄或原工作區的檔案 | **直接刪除 → 拒絕** | **直接刪除 → 拒絕** | **直接刪除 → 拒絕** |

和 `main` 不同的理由：

| 格子 | 理由 |
|---|---|
| 交給 bash 欄的「垃圾桶 → 拒絕」 | `main` 用 zsh 的規則自己執行 `set -e`。現在依 `SHELL` 交給 bash，不能用垃圾桶，依維護者 2026-12-24 的決定拒絕。 |
| 子目錄、內、相對、zsh：「拒絕 → 直接刪除」 | `main` 從原目錄判斷 `../f`，誤以為在工作區外。同一個刪除由 rush 執行時本來就直接刪除。**只有這一格比 `main` 寬**（維護者 2026-12-25 同意）。 |
| 工作區外、另一個 Git repo | `main` 沒有看前置的 `cd`，讓 shell 直接刪除；交出去之後不能再改用垃圾桶。 |
| 不確定、symlink、`PWD`、`CDPATH`、`cd -` | 不能確定 shell 會在哪個目錄執行，就不放行。「沒有刪除（1）」是 `main` 的 `cd -` 失敗。 |

`export D=$v` 的值在 bash 和 sh 裡不分詞，也不展開 glob。rush 以前會分詞，`bash -c` 的 shim 也有這個錯，這次一起修正。

**和 bash 的差別。** `tests/bash_requests.rs` 逐項和 `/bin/bash` 3.2 比對 stdout、狀態和工作目錄。這不代表 rush 執行的命令一定相同：只有比對過的形式有保證，展開、重導和變數仍有已知的差別，例如 `$GROUPS`、`$OPTIND` 等 bash 自己設定的變數、`echo .*`、`cat <<< $v` 的空白、`CDPATH`、`>&-`，以及 C locale 的 `case` 樣式與 `printf` 的寬度。清單見 [#305](https://github.com/chrischeng-c4/rush/issues/305)。環境變數 `SHLVL` bash 會設定，rush 不會。沒有和 bash 5 比對。stderr 有下列差別，`bash -c` 的 shim 本來就是這樣：

- rush 自己產生的錯誤訊息以 `rush:` 開頭，bash 是 `<bash 的路徑>: line N:`，文字也可能不同。
- 程式被 signal 結束時，bash 會多印一行，例如 `Terminated: 15`，rush 不印。

## `-c` 後面的選項

GitHub [#246](https://github.com/chrischeng-c4/rush/issues/246)。真正的 shell 看到 `-c` 後會繼續讀選項，第一個不是選項的參數才是命令。以前 shim 遇到不支援的選項就停下，把選項當成命令，得到 `rush: -e: command not found` 和狀態 127。

| `-c` 後面 | shim 的處理 |
|---|---|
| 只由 `c`、`l` 組成的選項，如 `-l` | rush 執行，和以前相同 |
| `--` 或單獨的 `-` | 選項結束，下一個參數是命令。以前 `-` 會被當成命令 |
| 其他以 `-` 或 `+` 開頭的參數，如 `-e`、`+e`、`-o pipefail`、無效的選項 | guard 檢查後，整條交給真正的 shell。錯誤訊息和狀態由該 shell 產生 |

**交出去之前的 guard。** 規則和語法回退相同：拒絕的命令、只有執行時才知道目標的命令，以及讀不懂而且含有受管制字詞的命令，都不交出去，狀態 126。

命令不一定是下一個參數。`-o` 會用掉後面的參數，而且各個 shell 的讀法不同：`-oerrexit` 在 zsh 是一個選項，在 bash 還要再讀一個名稱；`-O` 在 bash 要讀名稱，在 zsh 不用。系統的 `sh` 也可能是 zsh 或 dash。所以 shim 不猜是哪一種，而是把每個 `o`、`O` 都當成可能用掉一個參數，並檢查從第一個不支援的選項之後，到最遠可能是命令的參數為止。

多數形式的檢查剛好停在命令。命令之後的參數（`$0`、`$1` 等）不檢查，和一般形式相同。例外是有兩種讀法的選項：例如 `zsh -c -oerrexit <cmd> <名稱>` 也會檢查 `<名稱>`，它含有受管制的命令時會被拒絕。

**已知限制。** 選項可能改變 shell 讀命令的方式，例如 `bash -c -i +O interactive_comments` 會執行 `#` 後面的文字，`-i` 會載入使用者的設定檔。guard 仍以一般的語法判斷，和其他已知限制一樣是盡力而為，不是沙箱。

這項檢查只在有不支援的選項時執行。`-c <cmd>`、`-lc <cmd>`、`-c -l <cmd>` 不做額外的解析。

## `-c` 之前或同一個參數裡的選項

GitHub [#268](https://github.com/chrischeng-c4/rush/issues/268)。`bash -ec <cmd>`、`-ce`、`-e -c`、`-o pipefail -c`、`+x -c`、`--norc -c` 和上一節一樣，先經過 guard，再整條交給真正的 shell。以前看到第一個不支援的選項就直接交出去，命令沒有被檢查。

**會多拒絕的命令。** 這些形式由真正的 shell 執行，rush 不能在執行時檢查。所以除了 guard 本來就拒絕的命令，下面兩種也從執行變成拒絕（狀態 126），規則和語法回退相同：

- 執行時才知道目標的刪除，例如 `bash -ec 'rm -rf "$tmp"'`。
- 讀不懂而且含有受管制字詞的命令，例如 `bash -ec 'eval "$X" # rm -rf dir'`。

**怎麼判斷有沒有 `-c`。** 從第一個不支援的選項開始，用上一節的方法往後讀所有可能是選項的參數：

| 參數 | 讀法 |
|---|---|
| `-` 或 `+` 開頭，含有 `c` | 當成有 `-c`。`+c` 在 bash、zsh、dash 都和 `-c` 相同 |
| `--` 或 `+-` 開頭的長選項，如 `--norc` | 裡面的 `c`、`o` 不是 `-c`、`-o` |
| `--rcfile`、`--init-file`、`--emulate` | 用掉下一個參數。bash 也接受 `-rcfile`、`-init-file`，zsh 也接受 `+-emulate` |
| `--`、`-` | 選項結束，所以 `bash -s -- -c <文字>` 沒有 `-c`。例外是接在 `--rcfile`、`--init-file` 或 `--emulate` 後面時，它是那個選項的值，例如 `bash --rcfile -- -c <cmd>` 的 `--` 是檔名 |
| `+` | 後面仍可能有選項。它在 zsh 結束選項，在 bash 和 dash 不結束 |

找到 `-c` 時，從它的下一個參數檢查到最遠可能是命令的參數。找不到時是腳本檔、互動或 `-s`，和以前相同，直接交出去。例如 `bash -e run.sh -c <文字>` 的 `-c` 是腳本的參數，不檢查。

少數沒有 `-c` 的形式有兩種讀法，也會被檢查，例如 `bash -norc run.sh <參數>` 和 `zsh -oerrexit run.sh -c <文字>`。這些參數含有受管制的命令，或者讀不懂而且含有受管制的字詞時，才會被拒絕。

**已知限制。** macOS 的 bash 3.2 有 `--wordexp` 選項，會執行參數裡的 `$(…)`。它沒有 `-c`，目前直接交出去，guard 不檢查。

## 不在範圍

- 新增 in-process 工具（那是 004 至 007）。
- 改變 bash 或 sh 本身。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] rush 由 invocation 選擇 zsh、bash 或 sh 的規則，不需要任何 `RUSH_*` 變數或設定檔。
- [ ] 上面每項已知差異有一行結論：接手（並與該 shell 比對）、回退，或不做。
- [ ] 測試對 zsh、bash、sh 各比對 stdout、stderr、結束狀態，C 與 en_US.UTF-8 各一次。
- [ ] 比對用的 bash 是呼叫實際會使用的 bash；測試記錄版本（macOS 的 3.2，與 Homebrew 的版本若有）。
- [ ] 測試涵蓋 `bash -c '...'`、`sh -c '...'`、`#!/bin/bash` 與 `#!/bin/sh` 的 script 檔。
- [ ] hooks 與 status line 的次數與 CPU 量測結論寫入本 issue。
- [ ] 每個接手的形式在 `RUSH_TOOL_STRICT=1` 下不印出 `not an in-process form`。
- [ ] 用 001 的模式重算 bash 與 sh 的路線與原因。

## 風險

- bash 3.2 與較新版本的行為不同。比對的版本要寫清；版本不同時回退。
- 把 zsh 的規則用在 bash 呼叫上，會改變結果且不報錯。這是本議題最大的風險。
- hooks 與 status line 在 Claude Code 之外執行時，環境不同。量測要在 Claude Code 的呼叫環境中做。
