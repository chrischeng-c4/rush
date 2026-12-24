# 033 · guard 與之後才執行的命令

- 議題：[#263](https://github.com/chrischeng-c4/rush/issues/263)，屬於 [#101](https://github.com/chrischeng-c4/rush/issues/101)
- 優先：P0

## 問題

直接寫出的受管制命令會被拒絕，包在下列寫法裡卻會執行：

- 管線後面的 shell 放在區塊或 `eval` 裡：`… | { sh; }`、`… | (sh)`、`… | eval sh`。直接寫 `… | sh` 會被拒絕。
- 命令是字串，由 zsh 內建指令執行：`emulate zsh -c '…'`、`trap '…' EXIT`。`trap` 由 rush 執行時會在動作執行前檢查，整段交給其他 shell 時則沒有。
- 參數含大括號，由其他 shell 展開：`bash -c 'git push {…,origin} …'`。

## 做法

| 寫法 | 判斷 |
|---|---|
| 管線後面的區塊、`if`、迴圈、`case`、`eval`、`sh -c '…'`、`$(…)` | 裡面從管線讀命令的 shell 一律拒絕 |
| `emulate <模式> -c '…'` | 和 `eval` 相同 |
| `trap '…' <signal>` | 動作照一般規則判斷，執行時才知道的部分不拒絕 |
| 大括號 | 先展開，再用一般規則判斷一次，和原來的結果取較嚴的 |

### 管線後面的 shell

shell 沒有腳本，標準輸入又是管線時，執行的內容來自管線，guard 看不到。下列情況不受影響：

- 有腳本：`… | while read f; do sh build.sh "$f"; done`、`… | { sh -c 'cat'; }`。
- 區塊裡的 shell 有自己的輸入：`… | { sh < s.sh; }`、`… | while read h; do sh <<EOF … EOF; done`。
- 只印出說明或版本：`bash --version`、`bash --help`。

重導寫在管線的那一段本身時（`… | sh < f`、`… | { sh; } < f`）仍然拒絕，因為 zsh 會把管線和檔案接在一起讀（`MULTIOS`）。

同時修正怎樣算「沒有腳本」。以前只要有不是選項的字，或選項含有字母 `c`，就當成有腳本，所以 `… | bash --norc`、`… | bash -o pipefail`、`… | bash -s 參數` 會執行。現在依選項的意義判斷。

### `trap`

`trap 'rm -rf "$tmp"' EXIT` 很常見，目標要到執行時才知道。因此規則分成兩部分：

- 直接寫出的命令和直接輸入時相同。`sudo`、`git reset --hard` 拒絕；工作區外直接寫出路徑的 `rm`，由 rush 執行時移到垃圾桶，要交給其他 shell 時拒絕。
- 執行時才知道的部分不拒絕：目標含變數、樣式或 `~`、換過目錄後的相對路徑、命令名稱是變數。由 rush 執行時，仍會用展開後的參數再檢查一次；由其他 shell 執行時沒有檢查。

動作用雙引號寫時（`trap "rm -rf $tmp" EXIT`），變數的位置當成未知的文字，其餘照常判斷。rush 無法解析動作時，只有刪除命令就放行，有其他受管制的命令才拒絕。

動作裡有受管制的命令時，現在整段命令在開始前就拒絕。以前由 rush 執行時，前面的命令會先執行，到了動作才拒絕。

### 大括號

`{a,b}` 與 `{1..3}` 的展開結果是固定的，可以事先算出來。展開後超過 1000 個字時不展開，維持原來的判斷。`sh` 若不是 bash 就不會展開大括號，但 guard 用同一套規則。

## 列為限制

guard 是盡力而為的檢查，不是沙箱。下列情況不檢查：

- **`xargs` 從輸入補上的參數。** 內容要到執行時才知道。一律拒絕會擋下 `git branch --merged | xargs git branch -d`、`… | xargs git add` 等常見寫法，而 git 的分支名稱不能以 `-` 開頭，誤用的機會很低。`… | xargs rm` 與 `… | xargs sh` 照舊拒絕。
- **同一段命令先寫出檔案，再用 `source` 或 `sh` 執行。** 檔案在檢查時還不存在，內容可以由任何程式產生。只認得 `echo` 的話，換一種寫法就看不到，而 `sh s.sh` 執行的檔案本來就不檢查。
- **函式裡的 shell。** 函式定義在管線外面、在管線後面呼叫時，guard 不追蹤呼叫關係。
- **`… | . /dev/stdin`。** 常用來載入工具的補全設定，例如 `工具 completion zsh | source /dev/stdin`。
- **`trap` 裡執行時才知道的部分，** 理由見上文。`trap` 動作裡的 `cd` 也不影響後面命令的判斷。

## 可能的誤擋

- 管線後面的區塊先用 `exec < 檔案` 換掉輸入，再執行沒有腳本的 shell。
- `emulate zsh -c 'rm "$f"'` 會被拒絕，和 `eval 'rm "$f"'` 相同，因為一定由 zsh 執行。
- `… | bash -s 參數` 會被拒絕，和 `… | bash` 相同。

## 驗證

`tests/guard_later.rs` 用暫存目錄與假程式，涵蓋三個 shim 與 `--agent-prefix`，並檢查假程式沒有被呼叫。沒有受管制命令時，也檢查結果和真正的 zsh 相同。
