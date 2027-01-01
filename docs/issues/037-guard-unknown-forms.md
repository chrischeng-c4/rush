# 037 · guard 與不認得的請求

- 議題：[#287](https://github.com/chrischeng-c4/rush/issues/287)、[#229](https://github.com/chrischeng-c4/rush/issues/229)，屬於 [#101](https://github.com/chrischeng-c4/rush/issues/101)
- 優先：P0

## 問題

guard 判斷的內容，和 shell 實際執行的內容，在下列情況不同：

- rush 不認得工具請求的形式，或命令前面的部分讀得比 shell 寬鬆，之後把整段文字交給 shell。
- 名稱或參數在 guard 判斷之後還會改變：檔案系統不分大小寫，或參數含 NUL。
- shell 把字串參數再讀成程式碼一次。
- 名稱是 snapshot 裡的函式或 alias。

## 做法

### 交給 shell 之前的檢查

`rush-agent` 與 zsh shim 把工具請求交給 shell 之前，請求必須符合其中一項：

1. 從第一個 byte 到最後一個都是 Claude Code 已知的形式（`src/agent_outer.rs`，另外接受 `cd <固定路徑> && `），而且讀出的命令就是 guard 檢查過的那一個。這是平常的情況。
2. 整段文字通過 guard（`src/agent_forms.rs`）。

第 2 項照 shell 的語法解析整段文字，再用一般規則判斷。為了讓 Claude Code 改變形式後一般請求仍能執行，有三個部分另外處理：

| 部分 | 處理 |
|---|---|
| `eval '<固定文字>'` | 換成裡面的命令再判斷，和已知形式的規則相同 |
| 讀取 Claude Code 的 snapshot | 不算換目錄 |
| rm-guard 自測 | 只能用文字判斷時，自測的程式路徑不算刪除 |

因此不認得的形式裡，一般命令和寫明路徑且非受保護目標的刪除照常執行（包含工作區外的非受保護檔案；垃圾桶已於 2026-12-31 移除，見 [#330](https://github.com/chrischeng-c4/rush/issues/330)）。下列刪除仍會被拒絕：

- 受保護目標（家目錄本身、Git 專案根目錄、包含家目錄或 Git 根目錄的資料夾、系統路徑、`~/.Trash` 內容、`.` 與 `..` 等）與無法解析的路徑。
- 目標要到執行時才知道（rush 沒有機會在展開後再檢查），例如變數、萬用字元、命令裡換過目錄或經目錄不明包裝程式（如 `env -C "$dir"`）之後的相對路徑、`find -exec`。

Claude Code 改變形式時，這些刪除要等 rush 認得新形式才會恢復。

zsh shim 的外層和 bash、sh 使用同一個 `is_known`。不認得的外層也走第 2 項，請求本身由 `rush-agent` 檢查。

統計的原因名稱不變：`the form of the invocation is not known`。`rush stats` 看得到，stderr 沒有訊息。

有 bash snapshot 的請求，前面有 `cd` 時也從那個目錄再判斷一次，和 zsh 相同。

### 名稱與參數

- 在 macOS，受管制的程式名稱不分大小寫，和磁碟的預設相同。不查磁碟的設定：只有名稱含大寫或非 ASCII 字元時才轉換，平常沒有成本。只用文字判斷時，只看命令位置的名稱，日期格式之類的大寫字不受影響。
- `$'...'` 裡的控制字元（bash 的 `\cX`，zsh 的 `\C-X` 與 `\M-X`）照各 shell 的寫法解碼，執行與 guard 用同一個結果。guard 另外也用沒有解碼的文字判斷一次，取較嚴的結果。
- 命令有這種字元，又有會把文字當程式碼執行的命令（`eval`、`source`、`sh -c`、`trap`、`xargs`、`env` 等）時，直接拒絕，並請使用者改用 `\x18` 之類的寫法。各 shell 的讀法不同，分開判斷每個位置容易漏掉。這一條看整段原文，不靠語法解析。近 7 天 47,357 筆不同的 agent 命令裡沒有任何一筆用到。
- 參數含 NUL 時，除了原來的文字，也用去掉 NUL（rush 啟動程式時的作法）和截到 NUL 為止（shell 的作法）的文字各判斷一次，取最嚴的結果。

### 會再讀一次的文字

實測 zsh 5.9 與 bash 3.2，下列文字會再讀一次。只有裡面的命令受管制時才拒絕。

| 文字 | 範圍 |
|---|---|
| 陣列下標裡的命令替換 | shell 內建命令的參數、變數的值（包括 `${x:=值}`）、算術、`[[ -v ]]`、`printf` 與 `print -f` 的數值格式。下標的結尾照 shell 的規則，跳脫與雙引號裡的括號不算 |
| `functions`、`aliases` 等 zsh 特殊陣列的值 | 指派與會寫入變數的內建命令。值不固定時當成不固定的命令名稱；內容來自管線或檔案時拒絕 |
| `alias` 的值 | 命令本身的文字。`source` 的檔案不算 |
| 提示字串與啟動檔變數 | `PS4`、`PROMPT4`、`ENV`、`BASH_ENV`、`print -P` |
| 陣列的文字形式 | bash 的 `declare -a` |
| 程式名稱 | `hash`、`NULLCMD`、`READNULLCMD` |
| 程式碼參數 | `zstyle -e`、`zpty`、`sched`、`zregexparse`、`compgen -C`、`compgen -W`、`complete -C`、`mapfile -C` |

外部程式不會再讀自己的參數，`echo`、`printf %s` 等只印出文字的命令也不會，所以 `grep`、`git commit -m` 的文字不受影響。

### snapshot 的函式與 alias

請求交給 shell，而且用到 snapshot 定義的名稱時，guard 也讀那個定義，包括它再呼叫的定義。規則和 `trap` 相同（見 [033](033-guard-later-commands.md)）：只判斷直接寫出的部分，執行時才知道的部分不拒絕，否則 `nvm` 之類的函式都不能用。定義裡用管線交給 shell 的內容也是執行時才知道，不拒絕。

已知形式裡，只有命令可能用到定義的名稱時才讀 snapshot。名稱用 `$'...'` 寫出、或命令名稱不是固定文字時，也算可能用到；rush 無法解析的命令也會解開 `$'...'` 再找名稱。不認得的形式一定讀。

建立索引時，每個函式先判斷一次。沒有受管制內容、呼叫的函式也都沒有，而且結果不受目前目錄、儲存庫或檔案影響的，之後不必再讀；其他的記在索引裡，用到時才判斷。`nvm` 會呼叫上百個函式，沒有這個記錄時每次多 6 ms。只替同一個程式加上顏色等選項的 alias 也不必讀。

函式的結尾是語法完整的那一個 `}`，字串或 heredoc 裡的不算，縮排的函式（Claude Code 寫在 `if` 裡的）也一樣。引號確定已經關閉、下一行又是另一個定義時，不必解析。rush 無法解析的函式，結尾是下一行為定義的那一個 `}`。

新的 snapshot 第一次使用時建立這份記錄，本機約 19 ms（以前 4 ms），每個 snapshot 一次。

拒絕訊息會寫出是哪一個函式或 alias。

## 列為限制

- rush 無法解析的函式，結尾可能太晚，把後面的函式也算進去。後面的函式被用到時會拒絕，訊息說明找不到它的內容。如果字串裡又有看起來像結尾和下一個定義的文字，結尾可能太早。
- 函式依參數決定的動作（例如 `rm "$1"`）不判斷。
- 變數的內容來自命令以外的地方，或由命令在執行時組成。
- shell 在執行時才讀入的程式碼，以及在執行時複製的函式定義。
- 換目錄之後才執行的 `trap` 動作。snapshot 函式裡純屬執行時才知道的相對路徑與 `~` 刪除照規則不拒絕；一般 `trap` 不在 Git 工作區且交給其他 shell 時仍會拒絕（見 [033](033-guard-later-commands.md#trap)）。
- 加了引號的名稱（例如 `\st`）shell 不當成 alias，guard 仍以 alias 判斷，所以可能比 shell 嚴。

## 驗證

`tests/guard_unknown_forms.rs`：替身程式、暫存目錄，涵蓋 `--agent-prefix` 與三個 shim，有和沒有 snapshot。每類都有應該拒絕與相似但應該執行的案例。
