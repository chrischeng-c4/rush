# rush 議題索引

目標與順序見 [路線圖](../roadmap.md)。數字的來源與量測日期寫在各議題內。順序由 `rush:console` 排定。

優先級：P0 必須先做；P1 重要；P2 之後做；P3 有空再做。

| 編號 | 優先級 | 標題 | 狀態 | 依賴 |
|---|---|---|---|---|
| [001](001-measure-coverage-by-form.md) | P0 | 依形式量測覆蓋率 | 未開始 | — |
| [002](002-grep-many-files.md) | P0 | `grep` 多個檔案與資料夾 | 進行中（分支 `claude/grep-many-files-990d5a`，未審查） | D1 |
| [003](003-fewer-zsh-fallbacks.md) | P0 | 減少其他原因的 zsh 回退 | 未開始 | 001、011 |
| [004](004-small-tools-group-1.md) | P1 | 小工具第一組 | 未開始 | 008、010 |
| [005](005-xargs-and-awk-subset.md) | P1 | `xargs` 與 `awk` 子集 | 未開始 | 004、008、010 |
| [006](006-jq-subset.md) | P2 | `jq` 子集 | 未開始 | 008、010 |
| [007](007-file-and-system-state-tools.md) | P2 | 檔案與系統狀態工具 | 未開始 | 004、008、010 |
| [008](008-trial-and-rollout.md) | P0 | 試行與推出 | 未開始 | 001、002、003、011 |
| [009](009-pipelines-without-fork.md) | P2 | 無 fork 的 pipeline | 未開始 | 004、005、008、010 |
| [010](010-native-tool-safety.md) | P1 | 原生工具的安全 | 未開始 | 008 |
| [011](011-agent-mode-differs-from-zsh.md) | P0 | agent 模式：與 zsh 結果不同的情況 | 未開始 | — |

**011 完成之前，任何 agent 都不得使用 rush**（008 依賴 011）。

待使用者決定的事項（D1 至 D3）見 [路線圖第 7 節](../roadmap.md#7-待使用者決定)。
