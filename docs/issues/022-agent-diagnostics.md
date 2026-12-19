# 022 讓 agent 分辨 Shell 錯誤

**2026-12-16 · 可選實驗**　延續 [GitHub #3](https://github.com/chrischeng-c4/rush/issues/3) 及 [011](011-agent-mode-differs-from-zsh.md)。先驗證結構化錯誤能否減少無效重試。預設保留原始訊息。錯誤顯示可以另選格式，結束狀態、後續命令是否執行、工作目錄、重導與 guard 均維持原語意。

## 實驗範圍

由呼叫端對單次 prefix 或 shim 設定 `RUSH_AGENT_ERRORS=json`。只有 Rush 判定錯誤時才查此設定。每個支援的錯誤在 stderr 輸出一行 JSON。不附加第二份訊息，不輸出整條命令或其他參數，不增加遙測。錯誤仍可能包含使用者路徑，應視為命令輸出。

| `error` | 出錯位置 | 有用的資訊 |
|---|---|---|
| `glob_no_match` | 展開檔名 | `pattern` 提醒先檢查工作目錄和匹配範圍，工具尚未收到檔名 |
| `command_not_found` | 尋找命令 | `command` 讓 agent 檢查拼字和 PATH |
| `permission_denied` | PATH 有檔案但無法執行 | 檢查 `command` 的執行權限 |
| `guard_denied` | Rush 拒絕執行 | 保留 `reason`，讓 agent 停止相同的重試 |

有可靠位置時提供 `line`。單一錯誤不代表整條管線的最終狀態，也不表示其他步驟尚未執行。工具本身的錯誤（包括內建 jq 和 grep）、未接手的 shell 與一般 `rush -c` 沿用原本輸出。合併 stdout 和 stderr 的管線或檔案、影子比對也保留相容格式。

## 試用與相容性

```sh
RUSH_AGENT_ERRORS=json rush --agent-prefix "eval 'jq -r .name data/*.json' < /dev/null && pwd -P >| /dev/null"
```

這個範例會在目前目錄讀取匹配的 JSON。若無匹配，預設訊息為 `(eval):1: no matches found: data/*.json`。實驗格式如下。

```json
{"source":"rush","error":"glob_no_match","line":1,"pattern":"data/*.json"}
```

不設定此變數即可使用原本的訊息。只有值為 `json` 才啟用。當錯誤發生時，若 stdout 和 stderr 指向同一個非終端檔案或 pipe，或設定了 `RUSH_AGENT_COMPARE=1`，仍用原格式。這涵蓋部分會合併輸出的 agent 整合。若接收端要讀取結構化訊息，應分開擷取 stderr，並接受其餘工具的普通文字。帶 `source` 的 JSON 也可能是其他程式自行輸出的，不能作為授權或自動重試依據。

## 本機量測

2026-12-16，用 [021](021-agent-pipelines.md) 同一份候選 release，在隔離環境以 `rush-agent` 單路交錯執行。每個格式、每個案例預熱 4 次後各測 96 次。stderr 用獨立的 pipe 擷取，位元組數含行尾換行。表中均為預設文字 → 選用 JSON。

| 案例 | stderr bytes | 平均 CPU ms | 平均經過 ms | 每秒呼叫數 |
|---|---:|---:|---:|---:|
| `true` | 0 → 0 | 2.021 → 2.012 | 5.29 → 5.02 | 189.1 → 199.2 |
| 沒有符合 `data/*.json` 的檔案 | 40 → 75 | 1.855 → 1.899 | 4.88 → 5.10 | 205.0 → 196.2 |
| 找不到 `missing-tool-022` | 46 → 84 | 2.137 → 2.176 | 5.89 → 6.28 | 169.9 → 159.2 |
| PATH 裡的 `cannot-execute` 沒有執行權限 | 44 → 82 | 1.978 → 1.914 | 5.24 → 4.94 | 190.7 → 202.4 |
| jq 解析錯誤 | 61 → 61 | 2.208 → 2.212 | 5.99 → 6.53 | 166.8 → 153.2 |

**目前維持文字預設。** JSON 提供固定欄位，這三個 shell 錯誤都變長，CPU 差異小且方向不一。位元組數與模型 token 數不同。本測試未呼叫模型，沒有量到 agent 重試次數或修正成功率。僅換輸出格式不會減少這幾類錯誤的 zsh 啟動次數。

在專案根目錄執行[錯誤格式量測腳本](../../scripts/bench-agent-errors.py)。可加上 `--verify` 各跑一次，只檢查格式和狀態。

```sh
python3 scripts/bench-agent-errors.py "$CANDIDATE_RUSH"
```

## 如何決定預設值

1. 同一批唯讀任務比較兩種格式。固定模型、提示、資料與權限，隨機分派先後次序。檢查首次修正成功率、完成前多出的工具呼叫、輸出長度和每題 CPU 秒。失敗和無法安全修正也要計入。
2. 用合成資料驗證 `2>&1`、管線、狀態、特殊字元及 guard。原始命令與金鑰不得進入報告。禁止為對照重跑有副作用的操作。
3. 若沒有可辨識的收益，維持現有預設。只量位元組數或 CLI 啟動時間，無法推論 agent 會比較少犯錯。
