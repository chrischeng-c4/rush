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

因此不認得的形式裡，一般命令和工作區內寫明路徑的刪除照常執行。下列刪除會被拒絕，和已知形式交給 zsh 執行時的規則相同，因為 rush 沒有機會在展開後再檢查，也無法把檔案移到垃圾桶：

- 工作區外的檔案。
- 目標要到執行時才知道，例如變數、萬用字元、命令裡換過目錄之後的相對路徑、`find -exec`。

Claude Code 改變形式時，這些刪除要等 rush 認得新形式才會恢復。

zsh shim 的外層和 bash、sh 使用同一個 `is_known`。不認得的外層也走第 2 項，請求本身由 `rush-agent` 檢查。

統計的原因名稱不變：`the form of the invocation is not known`。`rush stats` 看得到，stderr 沒有訊息。

有 bash snapshot 的請求，前面有 `cd` 時也從那個目錄再判斷一次，和 zsh 相同。

### 名稱與參數

- 在 macOS，受管制的程式名稱不分大小寫，和磁碟的預設相同。不查磁碟的設定：只有名稱含大寫或非 ASCII 字元時才轉換，平常沒有成本。只用文字判斷時，只看命令位置的名稱，日期格式之類的大寫字不受影響。
- 參數含 NUL 時，除了原來的文字，也用去掉 NUL（rush 啟動程式時的作法）和截到 NUL 為止（shell 的作法）的文字各判斷一次，取最嚴的結果。

### 會再讀一次的文字

實測 zsh 5.9 與 bash 3.2，下列文字會再讀一次。只有裡面的命令受管制時才拒絕。

| 文字 | 範圍 |
|---|---|
| 陣列下標裡的命令替換 | shell 內建命令的參數、變數的值、算術、`[[ -v ]]`、`printf` 的數值格式 |
| `functions`、`aliases` 等 zsh 特殊陣列的值 | 指派與會寫入變數的內建命令。值不固定時當成不固定的命令名稱 |
| `alias` 的值 | 命令本身的文字。`source` 的檔案不算 |
| 提示字串與啟動檔變數 | `PS4`、`PROMPT4`、`ENV`、`BASH_ENV`、`print -P` |
| 陣列的文字形式 | bash 的 `declare -a` |
| 程式名稱 | `hash`、`NULLCMD`、`READNULLCMD` |
| 程式碼參數 | `zstyle -e`、`zpty`、`sched`、`zregexparse`、`compgen -C`、`compgen -W`、`complete -C`、`mapfile -C` |

外部程式不會再讀自己的參數，`echo`、`printf %s` 等只印出文字的命令也不會，所以 `grep`、`git commit -m` 的文字不受影響。

### snapshot 的函式與 alias

請求交給 shell，而且用到 snapshot 定義的名稱時，guard 也讀那個定義，包括它再呼叫的定義。規則和 `trap` 相同（見 [033](033-guard-later-commands.md)）：只判斷直接寫出的部分，執行時才知道的部分不拒絕，否則 `nvm` 之類的函式都不能用。定義裡用管線交給 shell 的內容也是執行時才知道，不拒絕。

已知形式裡，只有命令用到定義的名稱時才讀 snapshot。只替同一個程式加上顏色等選項的 alias 不因此讀 snapshot。Claude Code 自己的 `grep` 與 `find` 函式，在建立索引時判斷一次：完全沒有受管制的內容時記在索引裡，之後也不必讀。不認得的形式一定讀。

## 列為限制

- 函式依參數決定的動作（例如 `rm "$1"`）不判斷。
- 變數的內容來自命令以外的地方。
- 加了引號的名稱（例如 `\\st`）shell 不當成 alias，guard 仍以 alias 判斷，所以可能比 shell 嚴。

## 驗證

`tests/guard_unknown_forms.rs`：替身程式、暫存目錄，涵蓋 `--agent-prefix` 與三個 shim，有和沒有 snapshot。每類都有應該拒絕與相似但應該執行的案例。
