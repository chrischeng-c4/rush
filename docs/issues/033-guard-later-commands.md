# 033 · guard 與之後才執行的命令

- 議題：[#263](https://github.com/chrischeng-c4/rush/issues/263)、[#276](https://github.com/chrischeng-c4/rush/issues/276)，屬於 [#101](https://github.com/chrischeng-c4/rush/issues/101)
- 優先：P0

## 問題

直接寫出的受管制命令會被拒絕，包在下列寫法裡卻會執行：

- 管線後面的 shell 放在區塊或 `eval` 裡：`… | { sh; }`、`… | (sh)`、`… | eval sh`。直接寫 `… | sh` 會被拒絕（rush 能解析整段命令時）。
- 命令是字串，由 zsh 內建指令執行：`emulate zsh -c '…'`、`trap '…' EXIT`。`trap` 由 rush 執行時會在動作執行前檢查，整段交給其他 shell 時則沒有。
- 參數含大括號，由其他 shell 展開：`bash -c 'git push {…,origin} …'`。
- 用 here-document 或 `<<<` 把命令交給 shell，或由 `ksh '…'` 執行（#276）。
- 整段命令有 rush 不解析的語法時，管線後面的 shell（#276）。

## 做法

| 寫法 | 判斷 |
|---|---|
| 管線後面的區塊、`if`、迴圈、`case`、`eval`、`sh -c '…'`、`$(…)` | 裡面從管線讀命令的 shell 一律拒絕 |
| `emulate <模式> -c '…'` | 和 `eval` 相同 |
| `trap '…' <signal>` | 動作照一般規則判斷，執行時才知道的部分不拒絕 |
| 大括號 | 先展開，再用一般規則判斷一次，和原來的結果取較嚴的 |
| `sh <<EOF`、`sh <<< '…'` | 內容和 `sh -c '…'` 相同 |
| `source /dev/stdin <<EOF` | 內容和 `eval '…'` 相同 |
| `ksh '…' 參數…` | 參數接在後面，整串和 `ksh -c '…'` 相同 |
| 無法解析的命令裡的 `… \| sh` | 拒絕，和能解析時相同 |

### 管線後面的 shell

shell 沒有腳本，標準輸入又是管線時，執行的內容來自管線，guard 看不到。下列情況不受影響：

- 有腳本：`… | while read f; do sh build.sh "$f"; done`、`… | { sh -c 'cat'; }`。
- 區塊裡的 shell 有自己的輸入：`… | { sh < s.sh; }`、`… | { sh <&3; }`、`… | while read h; do sh <<EOF … EOF; done`。
- 只印出說明或版本：`bash --version`、`bash --help`。

重導寫在管線的那一段本身時（`… | sh < f`、`… | { sh; } < f`）仍然拒絕，因為 zsh 會把管線和檔案接在一起讀（`MULTIOS`）。

同時修正怎樣算「沒有腳本」。以前只要有不是選項的字，或選項含有字母 `c`，就當成有腳本，所以 `… | bash --norc`、`… | bash -o pipefail`、`… | bash -s 參數` 會執行。現在依選項的意義判斷。

### shell 的選項

找出內層 shell 的命令字串，以及判斷有沒有腳本，用的是同一套選項規則：

- `+c` 和 `-c` 相同，`bash +c '…'` 也會執行字串。
- `--rcfile`、`--init-file` 與 zsh 的 `--emulate` 後面有一個值。bash 也接受單一 `-` 的長選項，例如 `-norc`、`-rcfile 檔案`，但只在第一個短選項之前；之後的 `-rcfile` 是一串字母，含有 `-c`。zsh 接受 `+-emulate`。
- 合寫的選項裡，bash 的每個 `o`、`O` 各取後面一個值。zsh 與 ksh 的 `o` 後面的字母是選項名稱，沒有時才取下一個。zsh 的選項名稱 `shinstdin` 和 `-s` 相同。
- 單獨的 `+` 在 zsh 結束選項，在 bash 不結束。

### `trap`

`trap 'rm -rf "$tmp"' EXIT` 很常見，目標要到執行時才知道。因此規則分成兩部分：

- 直接寫出的命令和直接輸入時相同。`sudo`、`git reset --hard` 與受保護目標的 `rm` 一律拒絕；直接寫出且非受保護目標的 `rm` 直接刪除（包含工作區外；垃圾桶已於 2026-12-31 移除，見 [#330](https://github.com/chrischeng-c4/rush/issues/330)）。
- 目標執行時才知道的部分（目標含變數、樣式或 `~`、換過目錄後的相對路徑、命令名稱是變數）：
  - 在 Git 工作區內不拒絕，讓常見的 `trap 'rm -rf "$tmp"' EXIT` 可以執行。由 rush 執行時，仍會用展開後的參數再檢查一次；由其他 shell 執行時沒有檢查。未知目標與直接寫出的目標混在一起時，直接寫出的受保護目標仍會拒絕。
  - 不在 Git 工作區時維持執行時判斷（`Runtime`）：由 rush 執行時會用展開後的參數檢查，但整段交給其他 shell 或包在 `sh -c` 內時一律拒絕；未知目標與直接寫出的目標混在一起時也一樣。
  - 包裝程式改變執行目錄且目錄不明（例如 `env -C "$dir"`）時一律拒絕。

動作用雙引號寫時（`trap "rm -rf $tmp" EXIT`），變數的位置當成未知的文字，其餘照常判斷。rush 無法解析動作時，只有刪除命令就放行，有其他受管制的命令才拒絕。

動作裡有受管制的命令時，現在整段命令在開始前就拒絕。以前由 rush 執行時，前面的命令會先執行，到了動作才拒絕。

### 大括號

`{a,b}` 與 `{1..3}` 的展開結果是固定的，可以事先算出來。展開後超過 1000 個字時不展開，維持原來的判斷。`trap` 與 `source` 自己的參數不展開。`sh` 若不是 bash 就不會展開大括號，但 guard 用同一套規則。

### here-document 與 `<<<`

只看交給 shell 的內容。`cat <<EOF > file`、`python3 <<EOF`、`git commit -F - <<EOF` 等不受影響。

- shell 沒有腳本、從標準輸入讀命令時，內容用 `sh -c '…'` 的規則判斷。讀不懂的內容不會一律拒絕：裡面有受管制的字才拒絕。
- 前面有 `env`、`exec`、`time` 等，或 shell 在區塊、`eval`、`sh -c` 裡而 here-document 寫在外面（`{ sh; } <<EOF`），判斷方式相同。
- 內容有變數或命令替換時，由 rush 執行就在啟動 shell 前用展開後的內容判斷，和 `sh -c "$x"` 相同。整段交給其他 shell 時，整段文字有受管制的字才拒絕。
- shell 在區塊、`eval` 或 `sh -c` 裡，內容又有變數時，rush 執行時不再檢查，所以內容直接寫出受管制的字就拒絕。
- 前面有 `cd` 時，不知道內容從哪個資料夾開始執行。由 rush 啟動 shell 時會用實際的資料夾判斷，其他情況下，內容直接寫出的相對路徑 `rm` 會被拒絕。內容裡再用 `sh -c` 或 `eval` 包一層時相同（[035](035-guard-variables.md)）。

近 7 天的 Claude 工作紀錄（2026-12-24 統計，129,216 個命令）：

| 形式 | 次數 |
|---|---:|
| 有 here-document 的命令 | 11,717 |
| here-document 直接交給本機的 shell | 5 |
| 其中內容有受管制的字 | 1 |
| `<<<` 交給 shell | 0 |
| `source /dev/stdin` 搭配 here-document 或 `<<<` | 1 |
| 有 rush 不解析的語法，又把管線交給 shell | 0 |
| 使用 `ksh` | 1 |

以上用文字比對，是近似值。另外用新舊兩版的 guard 各判斷一次同一批命令，結果改變的只有 1 個：here-document 裡用 `rm` 刪除工作區外的暫存檔，路徑含變數。寫成 `sh -c '…'` 時原本就會拒絕。

### 無法解析的命令

原有規則是比對文字裡受管制的字。現在另外找管線後面第一個命令是不是沒有腳本的 shell，前面可以有 `{`、`(` 或 `env` 等前綴。引號裡的文字不算；`case` 的 `bash|zsh)` 與樣式 `(bash|zsh)` 也不算，所以括號裡的 `(…|sh)`，`|` 後面沒有空白時找不到。

這條規則用在整段命令、`sh -c` 的字串、here-document 的內容與 `trap` 的動作。

### `ksh`

ksh 找不到第一個參數指定的檔案時，會把它當成命令執行，其餘參數接在後面，例如 `ksh 'echo a' b` 會印出 `a b`。bash、zsh、dash 會回報找不到檔案。guard 用同樣的方式接起來判斷，所以 `ksh build.sh "$f"` 不受影響。

## 列為限制

guard 是盡力而為的檢查，不是沙箱。下列情況不檢查：

- **`xargs` 從輸入補上的參數。** 內容要到執行時才知道。一律拒絕會擋下 `git branch --merged | xargs git branch -d`、`… | xargs git add` 等常見寫法，而 git 的分支名稱不能以 `-` 開頭，誤用的機會很低。`… | xargs rm` 與 `… | xargs sh` 照舊拒絕。
- **同一段命令先寫出檔案，再用 `source` 或 `sh` 執行。** 檔案在檢查時還不存在，內容可以由任何程式產生。只認得 `echo` 的話，換一種寫法就看不到，而 `sh s.sh` 執行的檔案本來就不檢查。
- **函式裡的 shell。** 函式定義在管線外面、在管線後面呼叫時，guard 不追蹤呼叫關係。
- **rush 無法解析的命令裡，區塊中間的 shell。** 整段命令只要有 rush 不解析的語法，例如陣列 `a=(1 2)`、`((…))`、`for ((…))`、`function f { … }` 或 `<(…)`，就只能搜尋文字。管線後面的第一個命令會檢查，`… | { true; sh; }` 或 `… | while …; do sh; done` 不會。用 `source` 讀取的檔案無法解析時，也只比對受管制的字，因為常見的環境設定檔很長，誤擋的影響較大。
- **here-document 不是 shell 的標準輸入。** 例如 `sh /dev/fd/3 3<<EOF`、`exec <<EOF` 之後才執行 `sh`，或 `f <<EOF` 而函式 `f` 裡有 shell。guard 不追蹤描述符與函式呼叫。
- **shell 在區塊、`eval`、`sh -c` 或 `env -S` 裡，受管制的字又有一部分來自外面 here-document 的變數，** 例如 `{ sh; } <<< "$x"`。寫成 `sh <<< "$x"` 時會檢查。
- **`eval` 的字串裡有 `sh <<< "$x"`，** 只看字串本身的文字。`source` 的檔案裡有這種寫法，而整段命令要交給其他 shell 時也一樣。寫成 `sh -c "$x"` 時原本就有這個限制。
- **無法解析的命令裡，管線後面先寫重導再寫 shell，** 例如 `… | 2>/dev/null sh`，以及 `… | xargs sh`。
- **`ssh`、`docker exec` 等在別處執行的 shell。** guard 只管這台電腦，和 `ssh host '…'` 相同。
- **把管線複製到別的檔案描述符，再由 shell 讀取。** guard 不追蹤描述符從哪裡來。
- **`bash --wordexp`。** macOS 的 bash 3.2 會執行參數裡的命令替換。這是 bash 內部使用的選項，很少見。
- **`… | . /dev/stdin`。** 常用來載入工具的補全設定，例如 `工具 completion zsh | source /dev/stdin`。
- **`trap` 裡執行時才知道的部分，** 理由見上文。`trap` 動作裡的 `cd` 也不影響後面命令的判斷。

## 可能的誤擋

- 管線後面的區塊先用 `exec < 檔案` 換掉輸入，再執行沒有腳本的 shell。
- `emulate zsh -c 'rm "$f"'` 會被拒絕，和 `eval 'rm "$f"'` 相同，因為一定由 zsh 執行。
- 不在 Git 工作區時，`trap 'rm -rf "$tmp"' EXIT` 這類目標執行時才知道的刪除，整段要交給其他 shell 執行（或包在 `sh -c` 內）時會被拒絕，未知目標與直接寫出的安全目標混在一起時也一樣。在 Git 工作區內，或由 rush 直接執行，或目標直接寫出且非受保護位置時不受影響。
- 管線後面 `source` 的檔案裡，有函式會執行沒有腳本的 shell，即使沒有呼叫到也會被拒絕。
- `bash -c` 的字串含有 `[[ … ]]`，而且命令名稱是樣式（`./t*st`）時會被拒絕。沒有 `[[` 時原本就會拒絕。
- `… | bash -s 參數` 會被拒絕，和 `… | bash` 相同。
- 交給 shell 的 here-document 有 `rm "$f"` 或受保護目標的 `rm` 時會被拒絕，和 `sh -c 'rm "$f"'` 相同。內容先 `cd` 再用相對路徑 `rm` 時也一樣，即使目標不是受保護位置。`bash -n` 只檢查語法，內容也用同樣的規則判斷。
- 無法解析的命令，在 here-document 裡寫入含有 `… | sh` 的說明文字，或有 `| sh |` 儲存格的 Markdown 表格時，會被拒絕。改用寫檔工具，或把陣列等語法分到另一個命令。`case` 的樣式在 `|` 後面有空白（`bash | sh)`）時也一樣。

## 驗證

`tests/guard_later.rs` 與 `tests/guard_input.rs`（#276）用暫存目錄與假程式，涵蓋三個 shim 與 `--agent-prefix`，並檢查假程式沒有被呼叫。沒有受管制命令時，也檢查結果和真正的 zsh 相同。
