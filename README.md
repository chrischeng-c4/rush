# rush

`rush` 是用 Rust 寫的 shell，目標是讓 coding agent（Claude Code、Codex 這類工具）每次執行 `<shell> -c '<指令>'` 的開銷盡量小，同時提供一個精簡的互動模式。

- 語法：POSIX sh 的常用子集，加上少數幾個常見的 bash 寫法。
- 不支援的語法會明確報錯（結束狀態 2），不會默默做錯。
- 單一執行檔，唯一的相依套件是 `libc`。
- 與 `cap` 無相依關係；`cap` 之後可以把 `rush -c` 當成後端，但這個 repo 不改 `cap`。

量測結果在 [BENCHMARKS.md](BENCHMARKS.md)，包含 rush 比較慢的項目。

## 建置與測試

```bash
CARGO_TARGET_DIR=/tmp/cargo-target/rush-main cargo build --release
```

```bash
CARGO_TARGET_DIR=/tmp/cargo-target/rush-main cargo test
```

執行檔在 `/tmp/cargo-target/rush-main/release/rush`。

## 用法

```text
rush -c '<command>' [name [arg...]]   執行一段指令
rush script.sh [arg...]               執行 script 檔
rush                                  終端機上是互動模式；否則從 stdin 讀指令
rush -i                               強制互動模式
選項：-e -u -x -f、-o errexit|nounset|xtrace|noglob|pipefail、-s、-l（接受但不做事）
```

非互動模式不讀任何設定檔。互動模式只讀 `~/.rushrc`（設 `RUSH_NO_RC` 可略過）。

## 為什麼快

1. **不讀設定檔、啟動工作少**：非互動模式沒有 rc 檔；跳過 Rust runtime 的啟動程序；不連結用不到的動態函式庫。
2. **最後一個指令直接 `exec`**：`rush -c 'git status'` 不會多留一個 shell process 等它。
3. **外部程式用 `posix_spawn`**，不用 `fork`；環境變數沒改過時直接沿用原本的 `environ`；`PATH` 查找結果有快取。
4. **常用小工具在 process 內執行**：`cat`、`wc`、`head`、`tail`、`grep`、`sed`、`ls`（非終端機輸出）、`find`、`sort`、`uniq`、`cut`、`tr`、`basename`、`dirname`、`mkdir`、`touch`，以及從 cap 搬來的 `seq`、`id`、`whoami`、`uname`、`hostname`、`env`、`printenv`、`which`，各自只接受下表的形式。省掉一次 process 建立（這台機器上約 1–2 ms）。
5. **`$(...)` 的快速路徑**：`$(< file)`、純 builtin、內建工具都不 fork；單一外部程式直接 spawn，不多 fork 一層 subshell。
6. **pipeline 的各段**：外部程式直接 spawn；最後一段是內建工具時在 shell 內執行。

### 內建工具的安全規則

內建工具只接受一小組參數。參數超出範圍時，在做任何 I/O 之前就交給真正的外部程式，所以行為不會悄悄不同。另外：

- 只有當指令名稱經 `PATH` 解析到 `/bin/<name>` 或 `/usr/bin/<name>` 時才使用內建版本。`PATH` 前面有別的同名程式（例如 GNU coreutils）時，執行的是那個程式。
- 設 `RUSH_EXTERNAL=1` 可完全關閉內建工具。
- 互動模式一律不用內建工具：每個指令都是獨立的 process，才能用 Ctrl-C 中斷、用 Ctrl-Z 暫停。
- 內建工具讀的是 process 的 locale。script 裡改過 `LC_ALL`、`LC_CTYPE`、`LC_COLLATE`、`LC_NUMERIC`、`LC_TIME`、`LANG`、`TZ` 等變數，或指令前面有暫時的變數指定（`LC_ALL=C sort f`）時，一律執行外部程式。
- `env`、`printenv`、`which`、`uname` 讀的是 process 的環境。shell 的環境與啟動時不完全相同（`export`、`unset`、改過 `PATH`、`cd` 之後的 `PWD`，或啟動時 `PWD` 不是目前目錄）時，一律執行外部程式。Agent prefix 模式會套用 snapshot 的 `PATH`，所以這四個在那條路徑上是外部程式。
- 設 `RUSH_TOOL_STRICT=1` 時，內建工具不處理的形式不會交給外部程式，而是印出 `rush: <name>: not an in-process form` 並回傳 125。這是給測試用的，用來確認某個形式確實在 process 內執行。
- 測試 `tests/tools.rs`（190 個案例，另有 30 個形式確認在 process 內或不在 process 內）與 `tests/text_tools.rs`（C locale 182 個、`en_US.UTF-8` 69 個）逐一比對內建工具與系統程式的 stdout、stderr、結束狀態，含錯誤情況；後者另外確認其中 209 個形式確實在 process 內執行。

| 工具 | 內建版本接受的形式 | 其餘情況 |
|---|---|---|
| `cat` | 無選項或 `-n`；檔案或 stdin | 交給 `/bin/cat` |
| `wc` | `-l -c -w` 的組合。有 `-w` 且 locale 不是 C 時：只處理檔案，而且內容必須全是 ASCII | 無選項、`-m`、非 C locale 的 stdin 等交給 `/usr/bin/wc` |
| `head` | `-n N`、`-nN`、`-N`；stdin 或任意個檔案 | `-c` 等交給外部程式 |
| `tail` | `-n N`、`-N`、`-n +N`；stdin 或任意個檔案，每個檔案不超過 8 MiB | `-f`、`-c` 等交給外部程式 |
| `grep` | 選項為 `-i -v -c -n -q -F -E -l -o -h -H -r -R`、`-e 樣式`（可多個）、`-A/-B/-C N` 的組合；BRE 與 ERE（見下方 regex 的範圍）；stdin、多個檔案、`-r` 加目錄 | `-w -x -m -L -f`、長選項、`\{n\}`（BRE）、back reference、binary 檔、沒有 `-r` 的目錄、`-r` 遇到 symlink 或特殊檔、UTF-8 locale 下內容不是合法 UTF-8 的檔案、設了 `GREP_OPTIONS`、總大小超過 64 MiB：交給 `/usr/bin/grep` |
| `sed` | 選項 `-n -E -e`；位址 `N`、`N,M`、`N,$`、`$`、`/regex/`；指令 `p d q`、`s/re/替換/[g][p]`（替換字串可用 `&`、`\&`、`\\`），以 `;` 或多個 `-e` 連接 | `-i -f`、`{}`、`!`、`0` 位址、`\1`、替換字串裡的 `\n`、數字旗標、可匹配空字串的 `s` 樣式、其他指令：交給 `/usr/bin/sed` |
| `ls` | 輸出不是終端機；選項為 `-1 -a -A -l` 的組合；最多一個目錄 | 檔案運算元加 `-l`、其他選項、裝置檔、設了 `BLOCKSIZE`、`LC_TIME` 不是 C 或 `en_*`、終端機輸出：交給 `/bin/ls` |
| `find` | 一個以上的起點；`-name`、`-iname`、`-type f/d/l`、`-maxdepth N`、`-mindepth N`、結尾的 `-print` | 其他任何運算式（`-exec`、`-delete`、`-o`、`!`、`-newer`、`-size`…）、沒有起點：交給 `/usr/bin/find` |
| `sort` | 選項 `-r -n -u` 的組合；stdin 或一般檔案。UTF-8 locale 用 `strcoll` 排序 | `-k -t -f` 等、檔案不存在或不是一般檔、`-n` 在非 C locale 遇到 `,` 或讀 stdin：交給 `/usr/bin/sort` |
| `uniq` | 選項 `-c -d -u`；stdin 或一個檔案 | `-i -f -s`、輸出檔運算元：交給外部程式 |
| `cut` | `-d X -f LIST [-s]`、`-c LIST`、`-b LIST`；stdin 或檔案 | 多位元組分隔字元、`--` 長選項、UTF-8 locale 下 `-c` 遇到不合法 UTF-8 的檔案：交給外部程式 |
| `tr` | `tr SET1 SET2`、`tr -d SET`、`tr -s SET`；集合為 ASCII 字元、範圍 `a-z`、`\n \t \r \\`、`[:class:]` | `-c`、`-ds`、`[a*n]`、`[=x=]`、非 ASCII 的集合、UTF-8 locale 下的 class：交給 `/usr/bin/tr` |
| `basename` `dirname` `mkdir [-p]` `touch` | 無其他選項 | 交給外部程式 |
| `seq` | `seq LAST`、`seq FIRST LAST`、`seq FIRST STEP LAST`；整數，每個最多 6 位數 | 小數、7 位數以上（系統程式會印成 `1e+06`）、`-w -s -f`、step 為 0 或方向不對（系統程式報錯）：交給 `/usr/bin/seq` |
| `id` | 無參數，或 `-u -un -g -gn -G -Gn` 其中一個 | 指定使用者、其他選項、real 與 effective 身分不同：交給 `/usr/bin/id` |
| `whoami` `hostname` | 無參數 | 交給外部程式 |
| `uname` | 無參數，或 `-s -n -r -v -m -p -a` 其中一個 | 合併的選項（`-sr`）、環境裡有 `UNAME_*`：交給 `/usr/bin/uname` |
| `env` | 無參數（印出環境） | 任何參數、環境裡有 `DYLD_*`（macOS 啟動系統程式時會移除它們）：交給 `/usr/bin/env` |
| `printenv` | 無參數，或一個 `NAME` | 多個名稱、選項、`DYLD_*`：交給 `/usr/bin/printenv` |
| `which` | `which NAME...`、`which -a NAME...`；名稱不含 `/` | `-s`、含 `/` 的名稱、`PATH` 有空的項目：交給 `/usr/bin/which` |

內建的 regex 引擎（`src/regex.rs`）支援：一般字元、`.`、`[...]`（範圍、`[:class:]`、否定）、`^`、`$`、`*`，ERE 另有 `+ ? {n,m} |` 與群組；匹配採 POSIX 的 leftmost-longest。樣式含有其他語法（back reference、`\w`、`\b`、BRE 的 `\(\)` 與 `\{\}`、非 ASCII 字元）時，工具會交給外部程式。沒有採用 `regex` crate，量測見 `BENCHMARKS.md` 的「Agent path」一節。

## Agent prefix mode

Claude Code 的每個 Bash tool call 會以 `zsh -c '<invocation>'` 執行；設了 `CLAUDE_CODE_SHELL_PREFIX=<prefix>` 之後改成 `<prefix> '<invocation>'`，hook 指令與 status line 也走同一條路。rush 可以當這個 prefix：

```sh
ln -s /path/to/rush /some/dir/rush-agent      # 程式名稱是 rush-agent 時進入 prefix 模式
CLAUDE_CODE_SHELL_PREFIX=/some/dir/rush-agent claude
```

也可以寫成 `rush --agent-prefix '<invocation>'`。這只影響設了這個環境變數的那一個 session；rush 不會修改任何設定檔。

### 路由

| 情況 | 由誰執行 | trace 的 route |
|---|---|---|
| Bash tool call 的 invocation，而且指令在 rush 與 zsh 意義相同 | rush 自己執行；zsh 不啟動，snapshot 不載入 | `rush` |
| invocation 的形式 rush 不認得 | 原樣交給 `zsh -c` | `zsh` |
| 指令 rush 無法解析（zsh 專用語法）、用到 snapshot 裡的 alias 或 function、或 zsh 與 rush 解讀不同 | 原樣交給 `zsh -c` | `zsh` |
| 不是 Bash tool call（hook、status line、MCP server） | 原樣交給 `/bin/sh -c` | `sh` |
| guard 不允許 | 不執行，印出 `guard: not run: <原因>`，狀態 126 | `blocked` |

設 `RUSH_AGENT_TRACE=<檔案>` 時，每次呼叫會附加一行 `route<TAB>原因`。

**只加上無害旗標的 alias。** snapshot 裡的 alias 通常讓指令走 zsh。例外是 alias 的值為「同一個指令加上對這次呼叫沒有作用的旗標」，這時 rush 不經 alias 直接執行，結果與 zsh 相同：

| alias | 認得的值 | 這次呼叫必須符合 |
|---|---|---|
| `ls` | `ls -G` | 環境沒有 `CLICOLOR_FORCE` |
| `grep` | `grep` 加上 `--color=auto` 與 `--exclude-dir=...` | 每個參數都是 literal；沒有長選項；沒有含 `r`、`R`、`d` 的旗標（`--exclude-dir` 只在搜尋目錄時有作用）；環境沒有 `GREP_OPTIONS` |

共同條件：stdout 與 stderr 都不是終端機；指令文字裡沒有 `/dev/tty`、`/dev/std*`、`/dev/fd`、`COLOR`；snapshot 裡這個名稱沒有第二個定義（function 或另一個 alias）。任何一項不符合就照舊交給 zsh。其他 alias（`ll='ls -lh'`、`egrep='grep -E'` 等）一律走 zsh。

在這台機器上，`ls` 適用這條規則；`grep` 不適用，因為 snapshot 另外有 Claude Code 產生的 `function grep`。它有自己的規則，見下一段。

**Claude Code 的 `function grep`。** Claude Code 會在 snapshot 裡寫一個 `function grep`：大多數情況下執行它內建的 ugrep（`ARGV0=ugrep <claude 執行檔> -G --ignore-files --hidden -I --encoding=UTF-8 --exclude-dir=.git …`），少數情況執行 `command grep`。ugrep 與系統的 `grep` 結果不完全相同，所以 rush 只接手兩種形式：**搜尋單一個一般文字檔**，與**讀 stdin 的搜尋**（見下面的「讀 stdin 的 `grep`」）。其他照舊交給 zsh。搜尋單一檔案的全部條件：

| 項目 | 必須符合 |
|---|---|
| snapshot | `grep` 的定義只有這個 function，最多再加上一個上表的 alias；function 的內容是 rush 認得的那一版（比對雜湊，見下） |
| 位置 | `grep` 是整個指令的第一個簡單指令（前面沒有 `cd`、沒有寫檔的指令），不在 `( )`、迴圈、`if` 裡；前面沒有變數指定（`LC_ALL=C grep …`） |
| 參數 | 都是 literal；`grep [旗標] 樣式 檔案`，旗標在樣式之前；沒有長選項、沒有 `--` |
| 旗標 | 只有 `-n -i -c -l -o -w -x -q -v -h -H -s -E -F`、`-A/-B/-C 數字`、`-m 數字`（不是 0）、一個 `-e 樣式`。不接手的組合：`-c` 與 `-l` 或 `-o`；`-h` 與 `-H`；`-o` 與 `-w`、`-x` 或 `-A/-B/-C`；`-m` 與 `-A/-B/-C` |
| 檔案 | 剛好一個；存在；是一般檔案（不是目錄、不是 symlink）；16 MB 以內；內容是合法的 UTF-8，除了 tab 與換行沒有其他控制字元（所以 binary 檔、CRLF 檔都不接手）；檔名沒有 glob 字元；沒有 redirection 寫到同一個檔案 |
| 樣式 | 只有 ASCII；不以 `-` 開頭；不能匹配空字串（ugrep 不把空的匹配算作匹配，所以 `z*`、`.*`、空樣式都不接手）；只用這些寫法：一般字元、`.`、`[a-z0-9_]` 這類簡單的集合、`*`、`+`、`?`、`( )`、`|`、開頭的 `^`、結尾的 `$`、`\.`、`\*`、`\+`、`\|`。`-F` 時只有一般字元與 `.` |
| 檔案有非 ASCII 字元時 | 樣式只能是一般字元與 `\.`；不能有 `-i`、`-w`、`-x`（兩個程式對「一個字元」「單字邊界」「大小寫」的看法可能不同） |
| 目前目錄 | 不是 home、`~/Library`、home 的上一層、`/`（function 在這些目錄會多加旗標） |
| 其他 | 上一段的共同條件（輸出不是終端機等）；環境沒有 `GREP_OPTIONS` |

**讀 stdin 的 `grep`。** 沒有檔案參數、從 stdin 讀的形式（`… | grep 樣式`、`grep 樣式 < 檔案`）也由 rush 接手，不限於指令的第一個簡單指令：`cd x && … | grep`、pipeline 中段、`&&` 串接都可以。執行前只能檢查參數，所以分兩步：

1. 路由時：旗標與樣式符合上表（旗標的組合條件同上），不接手 `-c` 與 `-q` 同時出現，`grep` 前面沒有變數指定。以下情況整條指令交給 zsh，因為讀 stdin 的量或結束狀態會和 zsh 不同，不能等到執行時才退回：
   - `grep` 有 `-q`、`-m` 或 `-l`（會提早結束），而且它的 stdin 可能和後面的指令共用：它沒有自己的 `<`、`<<`、`<<<`，也不是 pipeline 中接在 `|` 後面的那一段。例如 `(grep -q x; wc -l) < f`、`cat f | { grep -m1 x; cat; }`、`while grep -q x; do …; done < f`。`cat f | grep -q x` 與 `grep -q x < f` 仍由 rush 執行。
   - 指令可能開啟 `pipefail`（`set -o pipefail`、`set -eo pipefail`、`set` 或 `command` 的參數不是 literal 而無法判斷，或 `trap` 的內容提到 pipefail 或不是 literal），又有讀 stdin 的 `grep`。
   - `trap` 的內容裡有 `grep`（rush 不檢查 `trap` 裡的指令）。
   - snapshot 裡（不在 function 內）有 `setopt pipefail` 這類敘述：這時 rush 完全不接手 `grep`。
2. 執行到這個 `grep` 時，rush 先把 stdin 讀進來，再判斷。以下條件都符合才由 rush 搜尋：
   - 內容是合法的 UTF-8，除了 tab 與換行沒有其他控制字元（binary、CRLF 不接手）；非空的內容結尾必須是換行。
   - 內容有非 ASCII 字元時，樣式只能是一般字元與 `\.`，而且沒有 `-i`、`-w`、`-x`。
   - 大小上限 **16 MB**。stdin 是一般檔案（`< 檔案`）時整份讀入；是 pipe 或其他 fd 時，**100 ms 內**必須讀到結尾，否則不接手。
   - stdin 不是終端機，也沒有關閉。

不符合時，只有這一個 `grep` 交給 zsh：rush 啟動 `zsh`，載入同一份 snapshot，執行原本的 function，並把已讀的內容加上剩下的 stdin 依序接給它。所以不會結束的輸入（`tail -f 檔案 | grep 樣式`）照樣邊讀邊印，只是最前面的輸出最多晚 100 ms。這時 trace（`RUSH_AGENT_TRACE`）會多一行 `grep<TAB>zsh: <原因>`。如果 rush 沒辦法把已讀的輸入交給 zsh（建立 pipe 或 process 失敗），`grep` 印出錯誤並回傳狀態 2，不會搜尋缺了一部分的輸入。

**已知差異：提早停止時讀取的量。** rush 讀多少輸入、上游會不會收到 SIGPIPE，和 zsh 裡的 ugrep 不一定相同。要看得到差異，通常需要三件事同時成立：輸入很大、`grep` 或它的上游提早停止、後面還有指令讀同一個 stdin（`tee` 那種則是上游另外有輸出）。以下是在 30000 行的 `big.txt` 上量到的例子，確切數字會隨 pipe 的時間點變動：

- `(grep foo | head -1; wc -l) < big.txt`：`wc` 在 zsh 是 0，rush 約 25000。ugrep 會讀完整個檔案；rush 的 `grep` 在 `head` 關閉 pipe 時就停了。這個 `grep` 沒有 `-q`、`-m`、`-l`，所以上面的路由規則不適用。
- `cat big.txt | (cat | grep -q foo; wc -l)`，以及 `(cat | grep -q foo; wc -l) < big.txt`：`wc` 在 zsh 是約 18500，rush 是 0。rush 先讀完輸入，上游的 `cat` 收不到 SIGPIPE。
- `cat big.txt | tee t | grep -q foo; wc -l < t`：`t` 在 zsh 只有約 11000 行，rush 是完整的 30000 行。原因和上一項相同。

**MULTIOS。** 同一個 fd 有兩個 redirection，或 redirection 加上 pipe（例如 `cmd > f | cat`、`cmd | wc < f`、`cmd > a > b`），zsh 會把輸出同時送到兩邊（`MULTIOS`）。rush 不自己實作這個行為，所以這類指令整條交給 zsh。

**提早結束的讀取。** `head`、`sed q` 這類提早結束的指令讀過的 stdin 檔案，位置會還回去，後面的指令可以接著讀（例如 `(head -1; grep -c foo) < 檔案`）。

較慢的上游（例如 `cargo build 2>&1 | grep error`）通常超過 100 ms，會走退回 zsh 的路，速度與原本相近。

這條規則綁在 Claude Code 產生的 function 上：

- 比對的版本是 **Claude Code 2.1.346**。`src/agent.rs` 的 `GREP_FUNCTION_HASH` 是那一版 function 內容的雜湊（不含 home 目錄與 `claude` 執行檔的路徑）。snapshot 裡的 function 雜湊不同時，rush 不接手任何 `grep`，全部照舊走 zsh，所以 Claude Code 改版後結果仍然正確，只是變回原來的速度。
- 檢查目前的 snapshot：`rush --agent-grep-hash ~/.claude/shell-snapshots/<最新的 snapshot>`，會印出雜湊與 `known` 或 `not known`。
- Claude Code 改版後如果是 `not known`：把新的 function 放進 `tests/fixtures/claude_grep_function.txt`（路徑換成 `@HOME@`、`@BASE@`、`@PARENT@`、`@CLAUDE1@`、`@CLAUDE2@`），把 `GREP_FUNCTION_HASH` 改成新值，然後重跑 `cargo test --test agent_prefix grep_function_of_claude_code`。這個測試把每個接手的形式與 zsh 經 snapshot 的 function（用這台機器的 `~/.local/bin/claude` 當 ugrep）比對 stdout、stderr、結束狀態，在 `C` 與 `en_US.UTF-8` 兩種 locale 下各一次，也確認不符合條件的形式確實退回 zsh。測試通過才提交新的雜湊。
- 即使雜湊沒變，`claude` 執行檔裡的 ugrep 也可能隨版本改變行為；升級 Claude Code 後重跑同一個測試即可確認。
- `find` 也是 Claude Code 產生的 function，rush 沒有接手，一律走 zsh。

invocation 的形式有兩種：有 prefix 時，Claude Code 把設定 shell 選項的那一段寫成 `{ \builtin shopt -u … || \builtin setopt …; } >/dev/null 2>&1 || true`；沒有 prefix 時是 `\builtin setopt … 2>/dev/null || true`。rush 兩種都認得（記錄檔見 `tests/fixtures/claude_invocations/`）。Claude Code 改了這個形式時，rush 會把所有呼叫交給 zsh：行為仍然正確，只是不會變快，trace 會寫 `the form of the invocation is not known`。

注意：除了上面兩段的例外，snapshot 裡定義的 alias 與 function 一律走 zsh。在這台機器上 `find` 是 snapshot 的 function，所以直接寫 `find` 不會用到內建工具；`grep` 只有單一文字檔與讀 stdin 的形式由 rush 執行（條件見上）；其他形式（多個檔案、`-r`）要寫成 `command grep …` 才會用到內建工具。

### Guard

規則與 cap 的 agent guard 相同：`sudo`、`doas`、`dd`、`diskutil`、`mkfs*`；目標不在目前目錄的 Git root 之下的 `rm`、`rmdir`、`unlink`；`find -delete`；`git reset --hard`、`git clean -f`。

差別在於 rush 有語法樹：執行前先檢查每個指令的字面參數；參數要展開後才知道的（`rm "$file"`），在 rush 啟動該程式之前再檢查一次。guard 會看進 `env`、`command`、`nice`、`nohup`、`time`、`exec`、`timeout`、`xargs`、`find -exec`、`sh -c`、`eval`。

限制：guard 看不進 script 檔，也看不進會再啟動其他程式的程式；指令交給 zsh 執行時，只能在執行前做文字層級的檢查。它用來防止意外，不是 sandbox。

### 驗證

- `tests/agent_prefix.rs`、`tests/agent_guard.rs`：以 `tests/fixtures/claude_invocations/` 裡記錄的真實 invocation 測試路由、fallback 與 guard。
- `cargo run --release --example agentbench -- --check`：量測三條路徑（zsh + snapshot + `cap run`、zsh + snapshot、rush prefix 模式），rush 沒有比較快時狀態為 1。
- `sh scripts/e2e-claude.sh`：用真正的 `claude -p` 跑三個指令（rush 執行、fallback 到 zsh、被 guard 擋下），三個都符合預期才以狀態 0 結束。需要 `claude` 已登入；每次執行會用掉一點 API 額度。這個 session 只讀 project 與 local 設定（`--setting-sources`），因為使用者設定裡的 PreToolUse hook 會在指令到達 shell 之前就先擋下第三個指令。

## 從 cap 來的部分，與後續清單

cap（`/Users/chrischeng/faberlines/cap`）之後會移除，它用 Rust 寫的指令要併進 rush（使用者決定，2026-12-12）。目前的狀態：

- **測試已搬進來**：`tests/cap_parity.rs` 是 cap 的 `tests/behavior_cap_command_replacement_parity.rs` 的案例與 fixture（867 個案例）。cap 以 `cap <argv>` 或 `cap run '<指令>'` 執行，這裡改成用 rush 執行同樣的指令，並與原程式比對標準輸出、標準錯誤與狀態。867 個案例在 rush 上全部相同。
- **程式沒有搬**：`grep`、`sed`、`cat -n`、`ls -l`、`head`/`tail`、`wc`、`find`、`sort`、`uniq`、`cut`、`tr` 在收到這個決定之前已經在 rush 內寫好並測過（`src/tools.rs`、`src/text.rs`），所以沒有再把 cap 的 `src/command_planner.rs`（22,638 行）裡對應的部分搬進來取代。兩者的做法也不同：cap 比對整條指令的文字，而且多數指令只在輸入夠大時才自己執行（例如檔案 1 MB 以上、目錄 1,024 個項目以上），其餘交給原程式；rush 是 shell，每個指令在語法樹上各自決定。
- **已搬的程式**：`src/captools.rs` 的 `seq`、`id`、`whoami`、`uname`、`hostname`、`env`、`printenv`、`which` 來自 cap 的 `command_planner.rs`（讀取身分、kernel 名稱、`PATH` 的部分是 cap 的程式；輸出改寫到 rush 的 `Io`，不用 `anyhow`）。與 cap 不同的地方，都是為了與系統程式完全相同：`seq 5 1` 會倒數（cap 印出空的結果）、7 位數以上與錯誤情況交給 `/usr/bin/seq`；`which` 用 `access(2)` 判斷可否執行；`env` 照 `environ` 的原樣印出。
- **沒有新的相依套件**：rush 仍然只依賴 `libc`。cap 的 planner 只用標準函式庫與 `anyhow`；之後搬程式進來時不需要 `anyhow`。

### 後續：cap 有、rush 還沒有在 process 內執行的指令

下列指令在 rush 上結果正確（由外部程式執行，上述測試涵蓋），只是每次要啟動一個程式：

| cap 的指令 | cap 支援的形式 |
|---|---|
| `nl`、`rev`、`paste`、`expand`、`unexpand`、`fold`、`comm`、`join` | 檔案 1 MB 以上的常用形式 |
| `awk` | 四種固定形式：計算含某字串的行數、計算行數、印第一欄、印兩欄 |
| `xargs` | `xargs echo`、`xargs wc -l` |
| `du` | `du -sk <路徑>` |
| `yes` | 只有 `yes \| head -n N` |

### 後續：pipeline fusion

cap 把約 200 種固定的 pipeline 合成一次執行，不建立 pipe 也不啟動程式，例如 `cat f | grep x | sort | uniq`、`find … | xargs wc -l`、`ls | grep x | wc -l`、`printf … | sort | uniq`。rush 目前的做法是：pipeline 的每一段各自執行，in-process 的工具在 fork 出來的子 process 裡執行，所以沒有 `exec`，但仍有 fork 與 pipe。把常見的組合合成一次執行是後續項目；`tests/cap_parity.rs` 已經有這些組合的案例可以直接驗證。

## 支援的語法

- 簡單指令、`;`、`&`、`&&`、`||`、`!`、pipeline `|`
- 引號：`'...'`、`"..."`、`\`、`$'...'`
- 變數與參數展開：`$x`、`${x}`、`${#x}`、`${x:-w}` `${x-w}` `${x:=w}` `${x:?w}` `${x:+w}`、`${x#p}` `${x##p}` `${x%p}` `${x%%p}`、`${x/p/r}` `${x//p/r}`、`${x:off:len}`、`$1`…`${10}`、`$@ $* $# $? $$ $! $- $0`
- 指令替換 `$(...)`、`` `...` ``；算術 `$((...))`（C 的整數運算子、指定、`? :`、`**`、`++`/`--`）
- `~` 展開、欄位分割（`IFS`）、glob（`* ? [...]`）
- 重導向：`<` `>` `>>` `>|` `<>` `<&` `>&` `n>&m` `n>&-`、here-document `<<` `<<-`、`<<<`、`&>`、`&>>`
- `if`/`elif`/`else`、`for`、`while`、`until`、`case`、`{ ...; }`、`( ... )`、函式 `name() { ...; }`
- builtin：`. : [ alias break builtin cd command continue echo eval exec exit export false fg bg getopts hash jobs kill local printf pwd read readonly return set shift source test trap true type umask unalias unset wait`
- `set -e -u -x -f`、`set -o pipefail`；`trap`（`EXIT`、`HUP`、`INT`、`QUIT`、`TERM`、`USR1`、`USR2`、`PIPE`、`ALRM`）

## 不支援（會明確報錯，狀態 2）

- `[[ ... ]]`、`(( ... ))`、陣列 `a=(...)`、`+=`、`function` 關鍵字、`select`
- process substitution `<(...)` `>(...)`、`|&`、`${!x}` 等其他 `${...}` 形式
- builtin `declare typeset let shopt pushd popd history`

script 有不支援的語法時，整份都不會執行（先完整 parse 再執行）。

## 與其他 shell 的已知差異

- script 檔會先整份 parse 再執行；語法錯誤會讓整份 script 不執行。
- `echo` 採 bash 的行為（支援 `-n -e -E`，預設不解讀 `\`）。
- 結束狀態採 bash 的慣例（例如重導向失敗是 1；`dash` 是 2）。展開錯誤（`${x?}`、除以零、`set -u`）狀態為 1，並中止整段指令。
- brace expansion（`{a,b}`）不展開，保持原樣（與 `dash` 相同）。
- 沒有 `CDPATH`。`cd` 用邏輯路徑。
- alias 只在互動模式有效，且只替換簡單指令的第一個字。
- `$(...)` 與 `read` 遇到非 UTF-8 的 bytes 時會以 U+FFFD 取代。
- pipeline 中外部程式那幾段的展開在 shell 本身執行，不在 subshell（例如 `x=1 | cmd $((x+=1))` 這類寫法的副作用會留在 shell）。
- 內建 `grep -i` 只處理 ASCII 樣式；其他情況交給 `/usr/bin/grep`。

## 互動模式

- 提示字元：目前目錄、git branch（直接讀 `.git/HEAD`，不執行 `git`）、上一個指令的狀態顏色。可用 `PS1`、`PS2` 自訂（會做參數與指令展開）。
- 行編輯：方向鍵、Home/End、Delete、Ctrl-A/E/B/F/K/U/W/L/D/C、Alt-B/F、Ctrl-←/→；支援 CJK 寬字元。
- 歷史：↑/↓ 或 Ctrl-P/N；存到 `~/.rush_history`（可用 `RUSH_HISTFILE` 改路徑，設為空字串則不存檔）。
- Tab 補全：第一個字補指令名稱，其餘補檔名。
- 終端機大小改變時（`SIGWINCH`）會立刻依新寬度重畫輸入列。
- 沒有：Ctrl-R 搜尋、語法上色、自動建議、可程式化補全。

### Job control

只在互動模式、且 stdin 是終端機時啟用。`rush -c` 與 script 不啟用（`fg`、`bg` 會回報 `no job control`，狀態 1）。

- 每個前景 pipeline 是一個 job，有自己的 process group，執行期間擁有終端機。Ctrl-C、Ctrl-Z 只送到這個 job，不會送到 rush。
- Ctrl-Z 暫停前景 job，rush 回到提示字元並顯示 `[n]  Stopped   <指令>`。`$?` 是 128 加訊號編號（macOS 上是 146）。
- `jobs` 列出 job；`fg [%n]` 帶回前景；`bg [%n]` 讓它在背景繼續；`kill [-訊號] %n` 送訊號給整個 job。
- `cmd &` 會成為背景 job，結束時在下一個提示字元前顯示 `[n]  Done`。
- 離開 rush 時，仍在暫停狀態的 job 會收到 `SIGHUP` 與 `SIGCONT`。

與 bash 的差異：

- job 被 Ctrl-Z 暫停後，同一行剩下的指令不會執行（例如 `sleep 100; echo done` 暫停後不會印 `done`；迴圈也會停止）。
- `$(...)` 裡的程式不會被 Ctrl-Z 暫停（shell 正在讀它的輸出）；Ctrl-C 仍然有效。
- job 訊息顯示的是整行輸入，不是個別 pipeline。
- 被訊號終止的背景 job 顯示為 `Done`，不區分 `Terminated`。
- 只認 `%n`、`%%`、`%+`；不支援 `%名稱`、`%-`、`disown`、`wait %n`。
- 在函式或 `{ ...; }` 裡，每個 pipeline 各自是一個 job；整個函式不能當成一個 job 暫停。
- `kill` 的參數沒有 `%n` 時，交給系統的 `/bin/kill` 執行。
- 指令執行期間預先輸入的控制鍵（例如方向鍵）由終端機的一般模式處理，不會被當成編輯鍵。

## 檔案

| 路徑 | 內容 |
|---|---|
| `src/parser.rs`、`src/ast.rs` | 語法分析 |
| `src/expand.rs`、`src/pattern.rs`、`src/arith.rs` | 展開、glob、算術 |
| `src/shell.rs` | 執行核心：pipeline、重導向、spawn |
| `src/builtins.rs` | builtin |
| `src/tools.rs`、`src/text.rs`、`src/regex.rs` | 在 process 內執行的小工具、文字工具、regex 引擎 |
| `src/captools.rs` | 從 cap 搬來的小指令：`seq`、`id`、`whoami`、`uname`、`hostname`、`env`、`printenv`、`which` |
| `src/agent.rs`、`src/guard.rs` | Agent prefix mode 的路由與 guard |
| `src/editor.rs`、`src/interactive.rs` | 互動模式 |
| `tests/parity.rs` | 與 `/bin/dash`、`/bin/bash` 比對輸出與結束狀態 |
| `tests/tools.rs`、`tests/text_tools.rs` | 內建工具與系統程式比對 |
| `tests/agent_prefix.rs`、`tests/agent_guard.rs` | Agent prefix mode 的路由、fallback、guard |
| `tests/cap_parity.rs` | cap 的指令案例（867 個），以 rush 執行並與原程式比對 |
| `examples/agentbench.rs`、`scripts/e2e-claude.sh` | Agent 路徑的量測與端到端檢查 |
| `tests/features.rs` | rush 自己的行為、錯誤訊息、pty 上的互動測試 |
| `examples/bench.rs` | 量測程式 |
