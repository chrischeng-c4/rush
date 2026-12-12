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
4. **常用小工具在 process 內執行**：`cat`、`wc -l/-c`、`head`、`tail`、`grep`（固定字串）、`ls`（非終端機輸出）、`basename`、`dirname`、`mkdir`、`touch`。省掉一次 process 建立（這台機器上約 1–2 ms）。
5. **`$(...)` 的快速路徑**：`$(< file)`、純 builtin、內建工具都不 fork；單一外部程式直接 spawn，不多 fork 一層 subshell。
6. **pipeline 的各段**：外部程式直接 spawn；最後一段是內建工具時在 shell 內執行。

### 內建工具的安全規則

內建工具只接受一小組參數。參數超出範圍時，在做任何 I/O 之前就交給真正的外部程式，所以行為不會悄悄不同。另外：

- 只有當指令名稱經 `PATH` 解析到 `/bin/<name>` 或 `/usr/bin/<name>` 時才使用內建版本。`PATH` 前面有別的同名程式（例如 GNU coreutils）時，執行的是那個程式。
- 設 `RUSH_EXTERNAL=1` 可完全關閉內建工具。
- 互動模式一律不用內建工具：每個指令都是獨立的 process，才能用 Ctrl-C 中斷、用 Ctrl-Z 暫停。
- 測試 `tests/tools.rs` 逐一比對內建工具與系統程式的 stdout、stderr、結束狀態（123 個案例，含錯誤情況）。

| 工具 | 內建版本接受的形式 | 其餘情況 |
|---|---|---|
| `cat` | 無選項；檔案或 stdin | 交給 `/bin/cat` |
| `wc` | `-l`、`-c`、`-lc` | `-w`、無選項等交給 `/usr/bin/wc` |
| `head` | `-n N`、`-nN`、`-N`；最多一個檔案 | 交給外部程式 |
| `tail` | `-n N`、`-N`、`-n +N`；最多一個檔案，檔案不超過 8 MiB | 交給外部程式 |
| `grep` | 選項為 `-i -v -c -n -q -F -E` 的組合；樣式不含 regex 特殊字元（或有 `-F`）；stdin 或一個檔案 | regex、多檔、`-r`、binary 檔等交給 `/usr/bin/grep` |
| `ls` | 輸出不是終端機；選項為 `-1 -a -A`；最多一個目錄 | `-l`、終端機輸出等交給 `/bin/ls` |
| `basename` `dirname` `mkdir [-p]` `touch` | 無其他選項 | 交給外部程式 |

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
| `src/tools.rs` | 在 process 內執行的小工具 |
| `src/editor.rs`、`src/interactive.rs` | 互動模式 |
| `tests/parity.rs` | 與 `/bin/dash`、`/bin/bash` 比對輸出與結束狀態 |
| `tests/tools.rs` | 內建工具與系統程式比對 |
| `tests/features.rs` | rush 自己的行為、錯誤訊息、pty 上的互動測試 |
| `examples/bench.rs` | 量測程式 |
