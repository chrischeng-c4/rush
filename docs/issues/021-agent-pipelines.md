# 021 讓 agent 在 Rush 裡組合搜尋、檔名和 JSON

**P0 · 2026-12-16**　先減少整段回退到 zsh、bash 或 sh。Rush 負責 shell 語意與各段之間的資料傳遞。直接執行必要的原生 CLI 可以達成這個目標。內建哪些形式另依淨 CPU 收益、工程量與維護成本決定。

## 要支援的組合

- `grep -l TODO src/**/*.rs | sort`。在 zsh 方言展開遞迴 glob，保留引號、隱藏檔、無匹配與錯誤語意。
- `find data -type f -name '*.json' -print0 | xargs -0 jq -r '.name' | grep '^a'`。檔名可能含空白、單引號、反斜線、中文或換行。NUL 才是檔名邊界。
- `jq -r '.items[] | select(.active) | .name' config.json | grep '^a' | head -n 2`。區分 jq 過濾器內的管線與 shell 的管線。複雜過濾器可直接交給 jq。
- `git --version | grep '^git version'`。允許內建與外部工具混用。原生 `git rm` 由 Git 管理 index 和工作區，與 Rush 的直接刪除規則分開。

## 驗收

1. 用一次性資料夾比對 stdout、stderr、狀態、工作目錄與執行次數。測 C 與 en_US.UTF-8、空輸入、錯誤 JSON、無匹配、pipefail 和下游提早結束。
2. 透過 agent prefix 與 zsh shim 核對整條命令的路由。對宣稱內建的形式加測 `RUSH_TOOL_STRICT=1`。只要求直接執行原程式的形式不用 strict 判定成敗。
3. 依 [003c](003c-snapshot-functions-and-aliases.md) 驗證 snapshot 函式。保留 Claude find 的工具選擇、搜尋範圍、順序與結束狀態。未知定義、未驗證選項和具有副作用的形式不得以同名工具逕行取代。
4. 依 [005](005-xargs-and-awk-subset.md) 檢查 xargs 組出的子命令與 guard。不可因改用外部工具或重試而重複執行副作用。依 [006](006-jq-subset.md) 比對 jq 的輸出與錯誤。
5. 用相同的 release 負載量測 CPU、經過時間與吞吐量。單獨報告一般短指令的共用成本，區分 shell 回退、直接執行外部程式與管線合併。
