# 032 · guard 與保留字後面的命令

- 議題：[#226](https://github.com/chrischeng-c4/rush/issues/226)，屬於 [#101](https://github.com/chrischeng-c4/rush/issues/101)
- 優先：P0

## 問題

`sudo true` 會被 guard 拒絕，`coproc sudo true` 與 `repeat 1 sudo true` 卻會執行。Rush 的語法樹把 `coproc`、`repeat` 當成一般命令，後面全是它的參數。guard 因此看不到真正的命令，整段又交給 zsh 執行。

用假程式逐一比對 zsh、bash、sh 的保留字與前綴後，同一個原因還有這些寫法：

| 寫法 | 會執行後面命令的 shell |
|---|---|
| `coproc 命令`、`coproc { … }` | zsh（bash 4 以後也有 `coproc`，macOS 的 bash 3.2 沒有） |
| `repeat N 命令`、`repeat N { … }` | zsh |
| `repeat N if [[ … ]] 命令`、`repeat N while [[ … ]] { … }`、`repeat N function { … }` | zsh |
| `time ! 命令` | zsh、bash、sh |
| `time { … }`、`time repeat …`、`time coproc …` | zsh |
| `{ … } always { …; }` | zsh |

另外兩種原因不同，但也是前綴讓 guard 漏看：

- `exec -la 名稱 命令`：選項合寫時，guard 把名稱當成命令。
- `… | command sh`、`… | time sh`：直接寫 `… | sh` 會被拒絕，前面多一個字就不會。

`foreach`、`select`、`for`、`if`、`while`、`case`、`function`、`[[`、`((`、`nocorrect`、`noglob`、`-`、`!` 寫在命令開頭時沒有漏洞。

## 做法

語法樹不變。guard 遇到這些保留字時，找出後面真正的命令，用一般規則再判斷一次。原來的判斷保留，兩者取較嚴的結果。以前拒絕、現在放行的只有 `exec -la sudo true` 這種寫法：`sudo` 在這裡是 `true` 的顯示名稱，不會執行。

- 只有沒加引號的字算保留字。`"repeat" 1 sudo` 在 zsh 裡是名為 `repeat` 的程式。
- `{` 後面的命令到下一個 `}` 為止，再從 `}` 後面繼續找。
- 語法樹會在 `if [[ a && b ]] 命令` 的 `&&`，以及 `if { a; b } 命令` 的 `;` 切開命令。所以 `]]` 與 `}` 後面的字也當成命令再判斷一次。
- 上一項有一種誤擋：bash 與 sh 裡 `}` 可以只是參數，但 `echo } sudo true` 也會被拒絕，因為只看字面分不出來。緊接在 `}` 或 `]]` 後面的是一般的字時不受影響；是樣式或大括號展開時（`echo } {a,b}`），和這種寫法出現在命令位置時一樣，也會被拒絕。
- 換目錄與 `source` 的判斷也看得到這些命令，例如 `repeat 2 cd ..; rm f` 與 `repeat 1 . ./s.sh`。
- 管線後面的 shell 先略過前綴（`command`、`exec`、`time`、`env` 等）再判斷。`command -v sh` 只印出名稱，不受影響。

> **規則更新（2026-12-31，[#330](https://github.com/chrischeng-c4/rush/issues/330)）：** 垃圾桶規則已移除。交給其他 shell 執行時，寫明路徑且非受保護目標的刪除改為放行，目標要到執行時才知道的刪除（如 `rm "$f"`）仍拒絕。以下為原紀錄。

這些命令一定由其他 shell 執行，那裡沒有垃圾桶。所以工作區外的 `rm` 和 `rm "$f"` 會被拒絕，和其他要交給 zsh 的命令相同。工作區內直接寫出名稱的 `rm` 照常執行。

bash 與 sh 沒有 `repeat`，但 guard 用同一套規則，所以 `repeat 1 sudo true` 在這兩個 shim 也會被拒絕。

## 不處理的情況

- 內容是字串、之後才執行，以及管線後面是複合命令或 `eval`：見 [033](033-guard-later-commands.md)。
- `{ …; } always { …; }` 由 zsh shim 執行時的 `always` 部分，見下面「zsh shim 與沒有對應的 `}`」。那是執行結果的問題，另外處理。

## zsh shim 與沒有對應的 `}`（[#264](https://github.com/chrischeng-c4/rush/issues/264)）

zsh 把單獨的 `}` 當成區塊結束，即使它寫在參數的位置。Rush 的語法樹當它是一般的字，所以 `{ echo a } always { echo b; }` 由 rush 執行時，`} always { echo b` 成了 `echo a` 的參數：`always` 沒有執行，狀態是 0。同樣的原因，zsh 視為語法錯誤的 `echo }` 也會被 rush 印出來。`--agent-prefix` 的 Claude 呼叫形式已經把這類參數交給 zsh。

zsh shim 一般的 `zsh -c` 也要交給 zsh，rush 不自己實作 `always`。條件依 zsh 的詞法：只有 zsh 視為區塊結束的 `}`，以及命令位置開頭的 `{`。檢查的位置：

- 命令的參數、`for` 的清單、`case` 的主詞與樣式、`[[ ]]` 的運算元、重導的目標（含函式本體的重導）。
- `trap` 的字面動作。動作要到執行時才讀取，那時已經不能交給 zsh，所以事先檢查。rush 讀不懂、動作裡又有 `}` 時，也交給 zsh。

zsh 當成普通文字的 `}`（例如字中間、引號之前、指派的值、`${x:-{}}`）仍由 rush 執行，裡面的 `rm` 照常移到垃圾桶。由 rush 讀取的 `source` 檔案也照舊由 rush 執行。

#### 交給 zsh 的刪除

zsh 執行的 `rm` 是系統的 `rm`，沒有垃圾桶，所以刪除照其他交給 zsh 的命令處理：工作區外，或目標要到執行時才知道的，拒絕；工作區內寫明路徑的照常執行。

只因為大括號才改交給 zsh 的命令，原本由 rush 執行，每個指令在執行時還會再檢查一次。交給 zsh 後沒有這次檢查，所以只放行下列內容，其他一律拒絕，即使裡面沒有刪除：

- 指令只有 `echo`、`:`、`true`、`false`、`cat`、`rm`、`rmdir`、`unlink`、`repeat`、`trap`。命令裡定義的函式不能呼叫；函式本體照同一套規則檢查。
- 開頭的 `{`、`}`、`always` 與 `command` 略過，看後面的指令。`command` 後面只能是 `repeat`、`trap` 以外的上列指令。
- `cat`、`rm`、`rmdir`、`unlink`、`trap` 的參數是字面值。
- 參數只有 `$x`、`${x}`、`${#x}` 這類不帶運算的寫法；`[[ ]]` 只有 `-n`、`-z`、`==`、`!=`。
- 沒有算術、只有重導的指令，或引號裡的 `$` 與反引號。
- 指派的變數名稱沒有大寫字母，也不是 `path`、`functions` 這類特殊變數。
- `trap` 的動作符合上述條件，而且不刪除、不推送。

guard 用同一套詞法讀大括號。

bash 與 sh shim 不交出這些命令，行為不變；guard 不分 shell，所以少數 bash 會當成參數的寫法也會按較嚴的結果判斷。

不涵蓋：命令名稱或 `trap` 的動作是變數時，內容在執行時才知道。

## 驗證

`tests/guard_reserved.rs` 用暫存目錄與假程式，涵蓋三個 shim 與 `--agent-prefix`，並檢查假程式沒有被呼叫。沒有受管制命令時，也檢查結果和真正的 zsh 相同。

`tests/zsh_stray_brace.rs` 比對 zsh shim 與 `/bin/zsh` 的輸出與狀態，以及 bash、sh shim 與原 shell。`tests/guard_glued_braces.rs` 檢查交給 zsh 的刪除。
