# 022 讓 agent 分辨 Shell 錯誤

**2026-12-16 · 可選實驗**　延續 [GitHub #3](https://github.com/faberline/rush/issues/3) 及 [011](011-agent-mode-differs-from-zsh.md)。先驗證結構化錯誤能否減少無效重試。預設保留原始訊息。錯誤顯示可以另選格式，結束狀態、後續命令是否執行、工作目錄、重導與 guard 均維持原語意。

## 實驗範圍

由呼叫端對單次 prefix 或 shim 設定 `RUSH_AGENT_ERRORS=json`。只有 Rush 判定錯誤時才查此設定。每個支援的錯誤在 stderr 輸出一行 JSON。不附加第二份訊息，不輸出整條命令或其他參數，不增加遙測。錯誤仍可能包含使用者路徑，應視為命令輸出。

| `error` | 出錯位置 | 有用的資訊 |
|---|---|---|
| `glob_no_match` | 展開檔名 | `pattern` 提醒先檢查工作目錄和匹配範圍，工具尚未收到檔名 |
| `command_not_found` | 尋找命令 | `command` 讓 agent 檢查拼字和 PATH |
| `permission_denied` | PATH 有檔案但無法執行 | 檢查 `command` 的執行權限 |
| `guard_denied` | Rush 拒絕執行 | 保留 `reason`，讓 agent 停止相同的重試 |

有可靠位置時提供 `line`。單一錯誤不代表整條管線的最終狀態，也不表示其他步驟尚未執行。工具本身的錯誤（包括內建 jq 和 grep）、未接手的 shell 與一般 `rush -c` 沿用原本輸出。合併 stdout 和 stderr 的管線或檔案、影子比對也保留相容格式。

## 如何決定預設值

1. 同一批唯讀任務比較兩種格式。固定模型、提示、資料與權限，隨機分派先後次序。檢查首次修正成功率、完成前多出的工具呼叫、輸出長度和每題 CPU 秒。失敗和無法安全修正也要計入。
2. 用合成資料驗證 `2>&1`、管線、狀態、特殊字元及 guard。原始命令與金鑰不得進入報告。禁止為對照重跑有副作用的操作。
3. 若沒有可辨識的收益，維持現有預設。只量字節數或 CLI 啟動時間，無法推論 agent 會比較少犯錯。
