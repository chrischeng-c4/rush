# 011 agent 模式：目前與 zsh 結果不同的情況

- 已完成（2026-12-14）。[PR #8](https://github.com/chrischeng-c4/rush/pull/8) 與 [PR #18](https://github.com/chrischeng-c4/rush/pull/18) 已合併，後者取代草稿 #9，見[進度紀錄](https://github.com/chrischeng-c4/rush/issues/4#issuecomment-7704452977)。
- 優先級：P0
- 依賴：無。**008（試行與推出）依賴本 issue：本 issue 完成之前，任何 agent 都不得使用 rush。**

## 錯誤文字與執行語意（2026-12-16）

預設延續 [GitHub #3](https://github.com/chrischeng-c4/rush/issues/3) 的相容行為。另以 [022](022-agent-diagnostics.md) 實驗可選的結構化訊息。允許改變錯誤文字的呈現，不改動 stdout、程式結束狀態、後續命令是否執行、工作目錄和副作用。原生工具的診斷保留。當錯誤也作為下一段輸入時，須維持相容。

## 問題

2026-12-13，rush:console 用安裝的 rush ab0f056，比對 zsh（使用真實的 snapshot）與 `rush --agent-prefix`，找到以下與 zsh 不同的結果：

1. **外部命令的 glob 沒有符合的檔案時，rush 停止整條命令。**
   - `ls *.zzz; echo after`：zsh 印出 `(eval):1: no matches found: *.zzz`，繼續執行，印出 `after`，結束狀態 0。
   - `ls *.zzz || echo after`：同樣的 zsh 行為，印出 `after`。
   - rush 印出 `rush: no matches found: *.zzz`，**停止整條命令**，結束狀態 1。後面的命令都沒有執行。**這是最嚴重的一項**，因為其餘的命令不執行，agent 會得到錯誤的狀態。
2. **內建命令的 glob 沒有符合時**：`echo *.zzz; echo after`，兩者都停止，結束狀態都是 1，只有錯誤訊息的文字不同（zsh 是 `(eval):1:` 開頭，rush 是 `rush:` 開頭）。
3. **en_US.UTF-8 的 glob 排序不同**：`echo *.txt`，zsh 得到 `_d.txt a.txt B.txt bom.txt c.txt`，rush 得到 `B.txt _d.txt a.txt bom.txt c.txt`。C locale 下 zsh 與 rush 的順序相同，只有 en_US.UTF-8 不同。
4. **以 UTF-8 BOM 開頭的檔案或 stdin**：`grep foo bom.txt` 在 rush 會印出 BOM，zsh 不會。

另外，分支 `claude/grep-many-files-990d5a` 有 `c372e5b`（BOM 的修正）與 `834b8b9`（錯誤訊息的文字）。這兩個提交**尚未審查**，本 issue 不假設它們正確。

## 範圍

1. **glob 沒有符合時**（第 1 點）：與 zsh 相同，命令不停止、後面的命令照常執行，結束狀態與 zsh 相同。對外部命令與內建命令分別確認。
2. **錯誤訊息的文字**（第 2 點）：決定是否與 zsh 相同。若不同，要在 README 的「已知差異」中寫明，而不是默默不同。
3. **glob 排序**（第 3 點）：確認 zsh 在 `en_US.UTF-8` 與 C 下的排序規則，讓 rush 與之相同。
4. **BOM**（第 4 點）：確認 zsh 經 snapshot 的 `grep` function 的行為，rush 與之相同。審查 `c372e5b` 後採用或重做。
5. **更廣的差分測試**：在 glob 與錯誤行為的範圍內，產生多組命令（例如各種 glob 形式、無符合、部分符合、錯誤的 redirection、`set -e`、`pipefail`），比對 rush 與 zsh 的以下項目：什麼會停止命令、什麼會繼續、stdout、stderr、結束狀態。目的是找出同類的其他差異。找到的差異各自開新的 issue 或寫進本 issue 的清單。

6. **bash 呼叫用了 zsh 的規則**（rush:console 的檢查，2026-12-13）：`src/agent.rs` 的 `zsh_path` 對名稱含 `/shell-snapshots/snapshot-bash-` 的 snapshot 選擇 `bash`，但只為了把命令交給它。由 rush 自己執行的呼叫，`run` 設定 `sh.opts.zsh = true`，不看 shell 的種類。結果：bash 的呼叫用 zsh 的語意執行，沒有錯誤訊息。在 [019](019-bash-and-sh.md) 完成之前，`snapshot-bash-` 的呼叫一律交給 bash，不由 rush 以 zsh 規則執行。

## 不在範圍

- 新增任何 in-process 工具（那是 002、004 至 007）。
- 改變 zsh 的行為。以 zsh 為準。

## 驗收條件

- [x] 不需要任何設定，且 agent 寫的命令不因此改變。
- [x] 第 1 點的兩個命令（`ls *.zzz; echo after` 與 `ls *.zzz || echo after`）各有一個測試，與 zsh 比對 stdout、stderr、結束狀態，結果相同。
- [x] 第 2 點的內建命令有測試，結束狀態相同；錯誤訊息的文字的結論已寫入 README。
- [x] 第 3 點：`echo *.txt` 在 C 與 en_US.UTF-8 各有測試，結果與 zsh 相同。
- [x] 第 4 點：`grep foo bom.txt` 與 stdin 以 BOM 開頭的測試，輸出與 zsh 相同。
- [x] 差分測試存在，可以重複執行，並列出所有不同的案例；目前已知的差異為零，或每一個都有 issue 編號。
- [x] `c372e5b` 與 `834b8b9` 的審查結論寫在本 issue 中（採用、修改或拒絕）。
- [x] 在 008 開始之前，這個 issue 的所有驗收條件都完成，並在路線圖中標示為完成。
- [x] 第 6 點：名稱含 `snapshot-bash-` 的 invocation 交給 bash，不啟動 zsh；測試對 bash 比對 stdout、stderr、結束狀態。測試記錄 bash 的版本（macOS 的 3.2，與 Homebrew 的版本若有）。

## 風險

- glob 的行為與 zsh 的 `NOMATCH`、`NULL_GLOB` 等選項有關。若 snapshot 有設定，結果會不同；差分測試要使用同一份 snapshot。
- 排序規則依 locale 與 zsh 版本而定。
- 差分測試若只測少數形式，會漏掉其他差異。測試的範圍要寫明。
- 若修正第 1 點，會改變所有 glob 的錯誤路徑；要確認 guard 的檢查仍在執行前完成。

## 結果（2026-12-14）

比對的對象：zsh 5.9、bash 3.2.57(1)-release（這台機器沒有 Homebrew 的 bash）、真實 snapshot 的選項。

### 做法

rush 能得到完全相同結果的形式就自己執行。其他形式在任何指令執行**之前**把整個呼叫交給 zsh。少數只在展開後才知道的情況（`test`、`[`、`printf` 的某些格式、算術的錯誤訊息），只把那一個 builtin 交給 `zsh -f -c`。

### 交給 zsh 的形式（`src/agent.rs` 的 `Check`）

- **指令名稱**：名稱不是 literal；zsh 自己的保留字與 rush 沒有的 builtin（例如 `print`、`source`、`[[`、`setopt`）；snapshot 裡的 alias 與 function（除了 README 寫的例外）。
- **builtin 的參數**：`cd`（兩個以上的字、其他旗標、有 `CDPATH` 或 `chpwd`）、`break`／`continue`（不在迴圈裡、次數不是正整數）、`exit`／`return`／`shift`（不是數字；`trap` 裡的 `exit`、`return`）、`read`、`unset`、`export`、`local`、`set`、`trap`、`wait`、`kill`、`command` 中少見的寫法。
- **`trap`**：`INT`、`TERM`、`HUP`、`QUIT`、`EXIT` 以外的訊號；函式、subshell、`$( )`、pipeline 或背景工作裡的 `EXIT`。
- **特殊參數**的指定（`status`、`path`、`argv`、`UID`、`options` 等）。
- **背景**：`a && b &`、`a || b &`（zsh 在 shell 本身執行前面的部分，所以 `cd dir && server &` 會改變目前資料夾）、`! cmd &`、`x=1 &`。
- **語法與展開**：`! !`、沒有 `{` 的 `}`、`=word`、字裡的 `<`、`>`、brace expansion、`**`、沒有 `]` 的 `[`、歷史修飾字（`$x:h`）、`$#name`、`$+x`、`$=x`、`$~x`、不認得的 `~user`、參數後的 subscript、`export` 參數裡的 `:~`。
- **算術**：小數、位元運算子、`[`、`#`、`<<`、`>>`、含底線的數字、`;`、引號或換行（zsh 可能把 `$((...))` 讀成 command substitution）。
- **redirection**：目標是 pattern；fd 不是數字；同一個 fd 有兩個目標（MULTIOS）。
- **pipeline**：最後一段會改變 shell 本身。
- **locale**：`C` 之類的 locale 下依字元切割的展開。
- **snapshot**：含有會改變指令意義的 `setopt`／`unsetopt`／`set`（例如 `nullglob`、`globdots`、`shwordsplit`、`nonomatch`、`pipefail`、`noclobber`），或有 `alias -g`、`alias -s`。
- **`snapshot-bash-`**：整個呼叫交給 bash。
- **`.zshenv`**：`/etc/zshenv` 或 `${ZDOTDIR:-$HOME}/.zshenv` 有註解與 `. "$HOME/.cargo/env"` 以外的敘述時，整個呼叫交給 zsh（rush 不讀這些檔案）。

### signal（2026-12-24，#215）

以 `/bin/zsh`、`/bin/bash`、`/bin/sh` 實測，macOS 的 `kill -l` 有 31 個名稱。原本 `kill` 只認得 12 個，`kill -0` 也被當成不認得的 signal。

`kill`（zsh）：

- 名稱不分大小寫，可以有 `SIG`。`-s` 只收名稱和 `0`；`-n` 和 `-數字` 收編號，超出範圍時由系統回報 `invalid argument`。
- `IOT`、`CLD`、`POLL`、`EXIT` 不是 zsh 的名稱。
- pid 只能是十進位數字，前面可以有 `-`。

`trap`：

- zsh 的名稱要大寫，可以有 `SIG`；bash 和 sh 不分大小寫。bash 列出時有 `SIG`，zsh 和 sh 沒有。
- `KILL`、`STOP` 可以設定，但不會執行。`CHLD` 在這三個 shell 都不會因前景程式結束而執行，所以 Rush 只記下來，不改 signal 的處理方式。`WINCH` 在 zsh 也是。
- Rush 自己的錯誤造成 SEGV、BUS、ILL、FPE、TRAP 時，handler 一返回就會重複同一個錯誤。macOS 的 `siginfo_t` 分不出這是錯誤還是 `kill` 送的，所以同一個 signal 在 trap 執行前重複超過 1000 次時，恢復系統預設，讓 Rush 以該 signal 結束。

zsh 自己收到 signal：

| | shell | `( )`、`$( )` | 啟動的程式 |
|---|---|---|---|
| HUP | 執行 `EXIT` trap，狀態 1 | 狀態 1 | 系統預設 |
| QUIT | 忽略 | 被 signal 終止 | 系統預設 |

- 啟動時已經被忽略的 HUP（例如 `nohup`）仍然忽略。
- `trap - HUP` 恢復成狀態 1；`trap - QUIT` 恢復成系統預設。
- 沒有 `EXIT` trap 時立刻結束。有的時候，Rush 停下正在等待的事（外部程式、`read`、`sleep`、`timeout`、`$( )`、內建工具的輸入、開啟 fifo 的重導），還原重導後執行 trap。內建工具不會拿讀到一半的資料繼續做事，例如 `xargs rm`。
- HUP 到達後 1 秒內還不能執行 trap 時（例如內建工具正在做很久的計算，或寫入沒有人讀的 pipe），直接以狀態 1 結束，不執行 trap。zsh 會立刻執行。
- HUP 觸發的 `EXIT` trap 執行時，HUP 被封鎖，trap 啟動的程式也是。這時其他 signal 的 trap 在 zsh 不執行，在 Rush 會執行；一般的 `EXIT` trap 裡兩者都會執行。
- 內建工具讀到但還沒輸出的資料不會寫出，例如 `cat` 讀 pipe 到一半；zsh 已經寫出。
- `timeout` 是內建工具，HUP 結束 Rush 後就沒有時間限制，被限時的程式會繼續執行；zsh 啟動的 `timeout` 還在，時間到仍會停止它。
- HUP 在 fork 前到達時，子程序不繼承這個狀態，會把工作做完。否則 `… | xargs rm` 的下游會把一半的資料當成全部。
- `lighthouse` 執行中收到 HUP 或 QUIT 時，先結束 Chrome 並刪除暫存檔，狀態是 129 或 131（027）。有 `EXIT` trap 時，HUP 清理後執行 trap，狀態 1。
- `x=$(<fifo)` 等待時收到 HUP：zsh 只有在 `eval` 裡（agent 的呼叫方式）才執行 `EXIT` trap，Rush 都會執行。
- 函式執行中收到 HUP：zsh 不執行外層的 `EXIT` trap，Rush 會執行。兩者狀態都是 1。
- 原生 `git switch` 進行中收到 HUP 時，先還原做到一半的工作，再結束。
- 使用者自己的 `HUP` trap 和其他 signal 的 trap 一樣：目前的指令做完後執行，shell 繼續。
- 原生 git 持有 lock 時收到 HUP，先移除 lock 再結束（#197）。
- subshell 不沿用外層的 trap，signal 恢復成上表的處理。原本 Rush 的 subshell 會吃掉這些 signal。

還不相同的：

- zsh 在 `trap 'x' CHLD` 後用 `wait` 等背景工作時會執行 trap；Rush 不會。
- `trap '' X` 之後，zsh 的 `( )`、`$( )` 和 `&` 不再忽略 X，pipeline 裡的 `{ }` 仍然忽略。Rush 和 bash 一樣都繼續忽略。啟動時就被忽略的 HUP、TERM 也是如此。
- agent 模式的 `trap` 只執行 `EXIT`、`HUP`、`INT`、`QUIT`、`TERM`，其他名稱仍把整個呼叫交給 zsh。

### 背景工作、`wait`、`EXIT` trap（2026-12-25，#274）

以 `/bin/zsh`、`/bin/bash`、`/bin/sh` 實測。

背景工作（`&`，沒有 job control）忽略 INT 和 QUIT：

- bash、sh：背景工作裡的 `( )`、`$( )` 和 pipeline 也忽略，`trap` 不能改回來。
- zsh：`trap` 可以改；背景工作裡的 `( )` 和 `$( )` 恢復系統預設，pipeline 和直接寫 `( … ) &` 仍忽略。
- 取消命令時，Claude Code 送 TERM 給整個 process group（2026-12-25 實測），背景工作照樣結束。只送 INT 給整個 group（在終端按 Ctrl-C）時，背景工作會留下來，和原本的 shell 相同。

啟動時就被忽略的 signal：bash、sh 的 `trap` 對它沒有作用，zsh 可以改。

`wait` 收到有 trap 的 signal 時立刻返回，然後執行 trap：

- bash、sh：狀態是 128 加 signal 編號。
- zsh：`wait $pid` 相同。沒有參數的 `wait` 依順序一個一個等工作：signal 只結束當下這一個工作的等待，跑完 trap 後接著等下一個還沒結束的工作，被中斷的那個不再等。狀態是最後一次實際等待的結果：被中斷是 128 加編號，否則 0；已經結束的工作不影響狀態。所以只有一個工作時是 128 加編號，立刻返回；有兩個時等第二個做完，狀態 0。

有 `EXIT` trap 的 shell 收到會結束它的 signal：

- bash、sh：`HUP`、`INT`、`TERM`、`USR1`、`USR2`、`ALRM`、`PIPE`、`XCPU`、`XFSZ`、`VTALRM`、`PROF` 會先執行 `EXIT` trap，再以同一個 signal 結束，trap 裡的 `exit` 不改變結果。`QUIT` 不執行。
- zsh：只有 `HUP`（見上文）。

`trap` 在錯誤結束前：`set -e` 要結束 shell 時，已經到達的 signal 先執行它的 trap，再執行 `EXIT` trap。

bash、sh 在函式和 `source` 之外的 `return` 印錯誤訊息、狀態 1，繼續執行下一個指令（`set -e` 時結束）。trap 裡也一樣。

互動模式忽略 TERM，和 zsh、bash 相同；`trap - TERM` 恢復成忽略。

`ERR`、`DEBUG`、`RETURN` 的 trap、`trap -l`、`kill -l` 和 `set -m`：

- shim 和 agent 模式把整個呼叫交給原本的 shell，在執行任何指令之前決定。
- `rush -c`、腳本和互動模式支援 `trap -l` 和 `kill -l`（bash 的格式），不支援 `ERR`、`DEBUG`、`RETURN` 和 `set -m`。

還不相同的：

- bash、sh 在等前景指令時收到 INT，會等指令做完；指令沒有被 INT 結束時，INT 被丟掉。Rush 立刻結束；有 `EXIT` trap 時馬上執行 trap，這時指令可能還在執行。送給整個 process group（在終端按 Ctrl-C）時也一樣：指令收到 INT 後可能先清理再結束，bash、zsh 等它做完，Rush 不等，`EXIT` trap 可能和指令的清理同時執行。
- zsh 的函式裡，trap 的 `return 3` 狀態是 0；Rush 是 3。
- bash、sh 在 `ABRT`、`EMT`、`SEGV` 等錯誤類 signal 結束前也執行 `EXIT` trap；Rush 不執行。
- 啟動時忽略的 signal，原本的 shell 在 `trap`、`trap -p` 列成 `trap -- '' INT`（背景工作裡也一樣）；Rush 不列。

### `$$`（2026-12-24，#273）

以 `/bin/zsh`、`/bin/bash`、`/bin/sh` 實測，`$$` 都是最外層 shell 的 pid。`( )`、`$( )`、`&`、pipeline 各段和巢狀的 subshell 都一樣，subshell 裡的 `EXIT` trap 也是。原本 Rush 每次 fork 都把 `$$` 換成子程序的 pid，後果有兩種：

- `(kill -HUP $$)` 把 signal 送給 subshell，外層繼續執行。
- 外層寫 `f.$$`，`( )` 裡讀 `f.$$` 時找不到檔案。

現在 fork 不再改變 `$$`，agent 模式、三個 shim、`rush -c` 和互動模式都相同。例外是診斷用的 `RUSH_AGENT_COMPARE=1`：它在另一個程序執行 Rush，`$$` 是那個程序的 pid，所以有 `$$` 的命令會記成不同。`sh -c 'echo $$'` 是另一個 shell，仍是它自己的 pid。

超過 8192 個位元組的 here-document 會用暫存檔，檔名需要每個程序不同的編號，所以用當下程序自己的 pid，不用 `$$`。否則 pipeline 兩段同時建立時會用到同一個檔名，其中一段讀不到內容。

`kill … $$` 現在會從 subshell 送到外層，所以 trap 執行中可能再收到同一個 signal，例如 `trap 'echo t; (kill -TERM $$; true)' TERM`。原本 Rush 會在 trap 裡再執行同一個 trap，一直重複到 stack overflow。實測各 30 次：

| trap 執行中收到同一個 signal | zsh | bash、sh |
|---|---|---|
| trap 自己執行 `kill … $$` | 結束後再執行一次 | 結束後再執行一次 |
| 由 trap 啟動的程序送出（`( )`、pipeline、`sh -c`） | 忽略 | 結束後再執行一次 |

Rush 和上表相同（`rush -c` 和 bash 相同），不會巢狀執行。每次都再送的 trap 在 bash 會結束，次數由它檢查 signal 的時機決定，Rush 也會結束，次數不保證相同；trap 自己每次都直接送時，zsh 不會結束，Rush 的 zsh 模式也不會。zsh 的 `x=$(kill … $$)` 有時會再執行，次數不固定，Rush 一律忽略。

trap 執行中改變自己時，之後的 signal 依新的設定處理，除了註明的地方，Rush 和原本的 shell 相同：

- 換成新的 trap（例如第一次 TERM 慢慢收尾，第二次強制結束）：bash 和 sh 等舊的 trap 結束才執行新的；zsh 對其他程序送的 signal 立刻執行新的，對 trap 自己送的則等結束。
- 移除（`trap - TERM`）：等待中的 signal 恢復預設效果，結束 shell。互動模式的 Ctrl-C 則停止目前的命令（bash 停不下只有內建指令的迴圈，Rush 和 zsh 可以）。
- 以 `return` 結束：等待中的 signal 仍會執行 trap，然後才離開函式。

相關的參數：

- `$PPID` 在 subshell 裡也是最外層 shell 的上層。agent 模式和 shim 把有 `$PPID` 的呼叫交給原本的 shell，結果相同。
- 要取得 subshell 自己的 pid，zsh 用 `$sysparams[pid]`，bash 4 以上用 `$BASHPID`（macOS 的 `/bin/bash` 是 3.2，沒有）。Rush 沒有這兩個參數，agent 模式和 shim 交給原本的 shell。三個 shell 都可以用 `sh -c 'echo $PPID'`，Rush 也相同。

還不相同的（和 subshell 無關，外層也一樣）：`$((PPID))` 在 Rush 是 0；`rush -c` 和互動模式沒有 `$PPID`。

### 已知的限制

- 同時執行的 process 寫出訊息的先後（pipeline 的兩端、背景工作）不保證相同；zsh 自己兩次執行也可能不同。
- `grep -r`、`find` 走訪途中遇到不能讀的資料夾時，stdout 與 stderr 合併後的行順序只用少數例子比對過。

### 兩個提交的審查結論

- `c372e5b`（BOM）：**採用**。`grep`、`cat`、`head`、`wc`、`read` 的 BOM 情況與 zsh 相同（測試 `byte_order_mark`）。另外修了 `C` locale 下 `${#x}` 沒有數 byte 的問題。
- `834b8b9`（錯誤訊息）：**重做**。它只處理單行指令的 glob 訊息。現在 `src/zsh.rs` 依 zsh 的規則產生所有訊息的前綴與行號。

### 測試

- `tests/agent_zsh.rs`：和 zsh（或 bash）比對固定的指令。
- `tests/kill_signals.rs`：每個 signal 名稱的 `kill` 與 `trap`，和 zsh、bash、sh 比對。目標只有測試自己啟動的程式。HUP 的測試會記錄送出的時間：電腦太忙、送出時命令可能已經結束的那一次不算，重新執行，連第一次最多共 5 次。準時送出的結果不會因為不同而重跑 Rush（#281）。
- `tests/agent_zsh_random.rs`：依 seed 產生指令，比對 stdout、stderr、結束狀態、目前資料夾與檔案。短版在一般測試與 CI；長版 `ZSH_SEED=<n> ZSH_CASES=<n> cargo test --release --test agent_zsh_random -- --ignored --nocapture`。rush 自己執行的比例約 45%（其餘是產生器刻意放進的 zsh 形式）。

