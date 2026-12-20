# codegraph 對 agent token 的量測：材料

結果與方法見 [../codegraph-agent-tokens.md](../codegraph-agent-tokens.md)。

| 檔案 | 內容 |
|---|---|
| `make_questions.py`、`questions.json` | 14 題與標準答案 |
| `instructions-b.md`、`instructions-c.md` | B、C 組附加到 system prompt 的說明。C 組取自 codegraph 1.6.7 的 `installer/instructions-template.js`（`codegraph install` 寫進 `CLAUDE.md` 的區塊，MIT，Copyright (c) Colby McHenry）；另外 MCP server 會自己送出 `mcp/server-instructions.js` 的指示 |
| `run.py` | 執行腳本 |
| `score.py` | 評分與彙整，輸出 `runs.csv`、`pilot.csv` |
| `analyze.py` | 配對比較與 bootstrap 信賴區間 |

## 評分規則

- 只讀回答中最後一個 `ANSWER: [...]`。沒有這一行或 JSON 壞掉記 0 分。
- 函式項目比對「相對路徑（含檔名）+ 函式名」；`Type::method` 只取方法名。
- 其他項目比對去掉反引號與前後空白的字串。`a7` 不分大小寫，並忽略 `RA_LOG=`、`rust-analyzer:` 前綴；`a6` 忽略 `RA_LOG=` 前綴。
- 每次執行算 precision、recall、F1；`correct` 表示 F1 = 1（集合完全相同）。流程題以列出的函式為事先訂好的檢查點。
- 失敗與逾時保留，分數照回答計（沒有回答就是 0）。
- 評分是程式比對，不看組別。

## 重跑

`WORK` 是暫存目錄（本次在 `/tmp` 下），需要：

- `WORK/bin/codegraph`：包住 codegraph 1.6.7 的腳本，設定暫存 `HOME`、`CODEGRAPH_TELEMETRY=0`、`DO_NOT_TRACK=1`、`CODEGRAPH_NO_UPDATE_CHECK=1`。
- `WORK/w/r-a`、`r-b`：rush `2192241` 的 `git archive`，移除 `AGENTS.md`、`docs/research/codegraph-*`；再 `git init` 並做一個 snapshot commit；`r-b` 另外 `codegraph init`。
- `WORK/w/a-a`、`a-b`：rust-analyzer `93f48034d8e96a3428438ad77da548025550bf84`，同上移除 `AGENTS.md`、`CLAUDE.md`、`.claude`。
- `WORK/zdot`：空目錄。

然後 `python3 run.py pilot "$WORK"`、`python3 run.py main "$WORK"`、`python3 score.py "$WORK"`、`python3 analyze.py`。
