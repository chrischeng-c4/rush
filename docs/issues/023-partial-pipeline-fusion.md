# 023 優先整條合併，保留必要的管線邊界

**P0 · Agent 執行**　延續 [009](009-pipelines-without-fork.md) 與 [021](021-agent-pipelines.md)。目標是在 Rush 能自己執行的連續區段內，減少子程序和核心 I/O。命令語法維持原樣。

## 驗收案例

| 寫法 | 期望執行方式 |
|---|---|
| `cat f \| grep foo \| wc -l` | 整條在同一個程序傳資料，內部不建 pipe 或暫存檔 |
| `cat f \| grep foo \| /usr/bin/wc -l` | 前兩段合併，只在送往外部 wc 時建 pipe |
| `/bin/cat f \| grep foo \| cut -c 1 \| /usr/bin/sort` | 中間合併，兩端走原本的程序和 pipe |
| `cat f \| grep foo \| /bin/cat \| sort \| uniq` | 外部 cat 前後各合併一組 |
| `find data -print0 \| xargs -0 jq -r .name \| grep '^a' \| sort` | 一般小型唯讀輸入爭取整條合併。保留快照函式、原生工具、NUL 和子命令 guard |

## 不可犧牲的行為

- 以實際解析的程式、參數、環境、重導和資料判斷。未驗證的形式保留原路徑。不能為了回退重讀已消耗的管線或重跑已執行的操作。
- 下游提早停止時，不能要求先讀完上游。保留 `pipefail`、SIGPIPE、zsh 最後一段對 shell 的修改、錯誤訊息、空輸入和含特殊字元的檔名。
- 比對 C 與 UTF-8 的輸出、狀態、工作目錄及執行次數。分別驗證整條合併、局部合併與完全不合併。用相同 release 負載比較 CPU time、經過時間和吞吐量，包含未使用管線的對照組。
