# rush 議題索引

目標與順序見 [路線圖](../roadmap.md)。數字的來源與量測日期寫在各議題內。順序由 `rush:console` 排定。

目標（2026-12-13）：rush 100% 替換 agent 的 zsh、bash、sh、小工具、`git`、`gh`、`glab`、`gcloud`；script 語言與建置程式不改寫。100% 是終點；在形式被證明之前，原來的程式執行它（回退）；回退只在 trace 顯示 14 天沒有使用、且使用者同意時移除。

優先級：P0 必須先做；P1 重要；P2 之後做；P3 有空再做。

| 編號 | 優先級 | 標題 | 狀態 | 依賴 |
|---|---|---|---|---|
| [001](001-measure-coverage-by-form.md) | P0 | 依形式量測覆蓋率 | 已完成（`src/form.rs`、`--agent-coverage`、`rush stats`） | — |
| [002](002-grep-many-files.md) | P0 | `grep` 多個檔案與資料夾 | 已完成（`LazyWalk` D1 固定順序 + 立即 flush） | D1（已決定） |
| [003](003-fewer-zsh-fallbacks.md) | P0 | 替換 zsh 的其他原因（總表） | 已完成（003a 至 003e 全部完成，`tests/zsh_fallbacks_parity.rs`） | 001、011 |
| [003a](003a-zsh-syntax.md) | P0 | zsh 語法 | 已完成（`parser::parse_zsh`、修飾子/`:offset`、`[[ ... ]]`、brace、`**/`; MULTIOS/process-sub/陣列回退） | 001、011 |
| [003b](003b-command-name-from-variable.md) | P0 | 命令名稱是變數 | 已完成（`Check::lit_vars` + 展開後 `guard::deny_argv`） | 001、011 |
| [003c](003c-snapshot-functions-and-aliases.md) | P0 | snapshot 的 function 與 alias；更新後的 function | 已完成（`KNOWN_GREP_VERSIONS` 雙版本 fixture + 無害 `diff` alias） | 001、011 |
| [003d](003d-zsh-builtins.md) | P0 | zsh 的內建命令 | 已完成（`builtins::zsh_which`、`typeset`、`setopt`；`source`/`.`/`time` 回退） | 001、011 |
| [003e](003e-last-pipeline-command.md) | P1 | 最後一段改變 shell | 已完成（`opts.zsh` 啟用 zsh `LASTPIPE`） | 001、011 |
| [019](019-bash-and-sh.md) | P1 | bash 與 sh | 已完成（`Dialect::{Sh,Bash,Zsh}` 與零設定 `shims/`） | 003a 至 003e、001、011 |
| [004](004-small-tools-group-1.md) | P1 | 小工具第一組 | 已完成（`sleep`/`cp`/`date`/`base64`/`timeout`/`tee`/`shasum`） | 008、010 |
| [005](005-xargs-and-awk-subset.md) | P1 | `xargs` 與 `awk` 子集 | 已完成（`src/awk_xargs.rs` + pipeline fusion + guard，`tests/awk_xargs_parity.rs`） | 004、008、010 |
| [006](006-jq-subset.md) | P2 | `jq` 子集 | 已完成（`src/jq.rs` + `gh --jq` 整合） | 008、010 |
| [007](007-file-and-system-state-tools.md) | P2 | 檔案與系統狀態工具 | 已完成（`src/fs_tools.rs` 7 工具 + `ps`/`lsof` 可行性實證、`tests/fs_tools_parity.rs`） | 004、008、010 |
| [008](008-trial-and-rollout.md) | P0 | 試行與推出（步驟 1 在階段 1 之後開始） | 已完成（`src/rollout.rs`、`RUSH_AGENT_COMPARE=1`、`scripts/check-claude-snapshot.sh`、`docs/trial-and-rollout.md`） | 001、002、011 |
| [009](009-pipelines-without-fork.md) | P2 | 無 fork 的 pipeline | 已完成（`try_run_fused_pipe`） | 004、005、008、010 |
| [010](010-native-tool-safety.md) | P1 | 原生工具的安全 | 已完成（`panic = "unwind"` + `catch_unwind` + guard） | 008 |
| [011](011-agent-mode-differs-from-zsh.md) | P0 | agent 模式：與 zsh 結果不同的情況（含 bash 呼叫交給 bash） | 已完成（`Flow::NoMatch`、`strcoll`、BOM、`snapshot-bash-`） | — |
| [012](012-gh-foundation.md) | P1 | `gh` 基礎：HTTPS、登入、JSON 輸出 | 已完成（`rush --daemon` `dlopen` `libcurl` HTTP/2 + RAM token） | D4、D5、010（`--jq` 依 006） |
| [013](013-gh-read-commands.md) | P1 | `gh` 讀取命令 | 已完成（`api` GET/GraphQL query、`issue`/`pr` `--json`、`pr diff`） | 012 |
| [014](014-git-read-commands.md) | P1 | `git` 讀取命令 | 已完成（`src/git/read.rs` + `dlopen` `libz.1.dylib`） | 008、010 |
| [015](015-git-writes-and-network.md) | P1 | `git` 寫入與網路 | 已完成（`src/git/write.rs` + `guard.rs` 寫入防護） | 014、008、010、D4 |
| [016](016-gh-writes.md) | P1 | `gh` 寫入 | 已完成（`rush --daemon` `gh_write` + `gh api -X DELETE` 防護） | 012、013 |
| [017](017-gcloud.md) | P1 | `gcloud` | 已完成（`src/gcloud.rs` in-process `config` + `daemon` API/token） | D5、008、010、D4 |
| [022](022-google-cli.md) | P0 | Google 生態系原生支援 | 五個 CLI 首批已通過本機驗收，後續分批擴充 | 001、010、012、017 |
| [022a](022a-routing.md) | P0 | 指令分類、路由與基準量測 | 路由與啟動基準已驗證 | 001、017 |
| [022b](022b-google-api.md) | P0 | Google API、驗證與 HTTP 共用基礎 | 共用讀取已實作 | 012、017、022a |
| [022c](022c-gcloud.md) | P0 | gcloud 擴充 | 前三批、表格、YAML、投影與跨頁多欄排序和篩選 | 022b |
| [022d](022d-storage.md) | P0 | Cloud Storage 與 gsutil | 目錄、萬用字元、容量、MD5 與分段 cat | 022b |
| [022e](022e-workspace.md) | P0 | Google Workspace CLI | 16 服務、39 個 GET、schema、Sheets +read、分頁與四種格式 | 022b |
| [022f](022f-kubectl.md) | P0 | Kubernetes 設定與 API | 22 種資源、表格、logs、JSONPath、探索、top、describe 與單次 wait 子集 | 022a、022b |
| [022g](022g-kustomize.md) | P0 | YAML 子集與 Kustomize 渲染 | 本機 overlay、patch、component、replacement、多行 YAML 與 generator 子集 | 022a |
| [022h](022h-credentials.md) | P0 | 既有登入、GKE 外掛與憑證相容 | 取證與 GKE 部分完成 | 022b、022e、022f |
| [022i](022i-streaming.md) | P0 後續 | 串流、大型資料與進階格式 | 分頁、取消與大型管線已驗證 | 022c–022g |
| [022j](022j-writes.md) | P0 後續 | 寫入、部署與 guard | 保留外部執行 | 022h、022i |
| [022k](022k-verification.md) | P0 | 相容性驗證、效能及推出 | 本機驗收 473 種形式及 311 組 API 情境，尚未試行 | 貫穿各階段 |
| [022l](022l-ecosystem.md) | P1–P3 | 其他 Google 生態 CLI | 未驗收 | 首批 P0 驗收 |
| [018](018-glab.md) | P3 | `glab` | 已完成（`src/glab.rs` + `rush --daemon` `glab_read`/`glab_write` + guard，`tests/glab_parity.rs`） | 012、D5 |

**011 完成之前，任何 agent 都不得使用 rush**（008 依賴 011）。

回退的規則見[路線圖第 4 節規則 9](../roadmap.md#4-每個內建命令與回退的規則)。寫入命令的規則見規則 11。

待使用者決定的事項見[路線圖第 7 節](../roadmap.md#7-待使用者決定)：D1 已決定；D2、D3 未決定，D4 與 D5 已有既定做法。階段 9 的決策見 [022](022-google-cli.md)。
