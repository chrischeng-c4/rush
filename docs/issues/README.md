# rush 議題索引

目標與歷史排程見[路線圖](../roadmap.md)。各議題保留當時的優先級、量測日期與資料來源。

**工作項目以 GitHub 為準（D2，2026-12-19 決定）**　工作項目、驗收條件和進度見 GitHub issues。每次迭代有自己的 epic，整體先後次序見 [#4](https://github.com/chrischeng-c4/rush/issues/4)，錯誤修正歸到 [epic #101](https://github.com/chrischeng-c4/rush/issues/101)。本目錄的檔案是規格、設計和歷史紀錄，留在原位，不搬移、不改名、不刪除。新的工作先開 GitHub issue；需要規格時，再補在這裡。

**產品優先級**　Agent 執行是 P0，人類 REPL 是 P1。Agent 路徑優先保證相容性與安全，再降低每次呼叫和整機的 CPU 成本。REPL 以操作體驗為主，介面工作只在互動時發生。

**新議題如何排序**　先確認依賴和正確性。效能議題用同一期間的受影響呼叫次數乘上每次平均可省的 CPU time，並列出共用路徑新增的成本。REPL 議題則描述人要完成的操作與驗收方式。詳見[效能與互動設計原則](../performance.md)。

**目前的 P0（2026-12-16）**　先減少整段回退到 zsh、bash、sh。優先驗證 [`find`、`grep`、glob、`xargs`、`jq` 的組合](021-agent-pipelines.md)。大型或實作維護成本過高的 CLI 可由 Rush 直接執行。各工具舊議題中的「回退到原程式」指直接啟動該工具，與交回 shell 分開統計。

下表的 P0 至 P3 是個別議題的排程優先級。即使 Agent 是最高產品優先級，使用量低的單一工具仍可排在較後面。

| 編號 | 優先級 | 標題 | 狀態 | 依賴 |
|---|---|---|---|---|
| [001](001-measure-coverage-by-form.md) | P0 | 依形式量測覆蓋率 | 已有分類器、`--agent-coverage` 與 `rush stats`，離線彙整待核對 | — |
| [002](002-grep-many-files.md) | P0 | `grep` 多個檔案與資料夾 | 已完成（`LazyWalk` D1 固定順序 + 立即 flush） | D1（已決定） |
| [003](003-fewer-zsh-fallbacks.md) | P0 | 替換 zsh 的其他原因（總表） | 已完成（003a 至 003e 全部完成，`tests/zsh_fallbacks_parity.rs`） | 001、011 |
| [003a](003a-zsh-syntax.md) | P0 | zsh 語法 | 已完成（`parser::parse_zsh`、修飾子/`:offset`、`[[ ... ]]`、brace、`**/`; MULTIOS/process-sub/陣列回退） | 001、011 |
| [003b](003b-command-name-from-variable.md) | P0 | 命令名稱是變數 | 已完成（`Check::lit_vars` + 展開後 `guard::deny_argv`） | 001、011 |
| [003c](003c-snapshot-functions-and-aliases.md) | P0 | snapshot 的 function 與 alias；更新後的 function | 已完成（`KNOWN_GREP_VERSIONS` 雙版本 fixture + 無害 `diff` alias） | 001、011 |
| [003d](003d-zsh-builtins.md) | P0 | zsh 的內建命令 | 已完成（`builtins::zsh_which`、`typeset`、`setopt`；`source`/`.`/`time` 回退） | 001、011 |
| [003e](003e-last-pipeline-command.md) | P1 | 最後一段改變 shell | 已完成（`opts.zsh` 啟用 zsh `LASTPIPE`） | 001、011 |
| [019](019-bash-and-sh.md) | P1 | bash 與 sh | 已完成（`Dialect::{Sh,Bash,Zsh}` 與零設定 `shims/`） | 003a 至 003e、001、011 |
| [020](020-claude-prefix-fallbacks.md) | P0 | Claude Code 2.1.348 的垃圾桶保護與重複回退 | 已修正內層自測與指令替換；2026-12-31 決定移除垃圾桶規則（[#330](https://github.com/chrischeng-c4/rush/issues/330)）。外層 login 語意保留，每次約用 6.6 ms CPU，維護者 2026-12-24 決定不省掉外層 zsh（[#262](https://github.com/chrischeng-c4/rush/issues/262)）。bash 與 sh shim 認得外層，不再擋下請求（[#284](https://github.com/chrischeng-c4/rush/issues/284)）。延續 GitHub [#23](https://github.com/chrischeng-c4/rush/issues/23)、[#24](https://github.com/chrischeng-c4/rush/issues/24) | 001、007、019 |
| [021](021-agent-pipelines.md) | P0 | 檔案搜尋、glob、xargs 與 JSON 管線 | 已在本機驗證常見管線，保留原生 CLI | 003a、003c、005、006、019 |
| [022 Agent](022-agent-diagnostics.md) | P0 | Agent 的錯誤訊息 | 選用實驗。預設相容，尚未量到修正成功率差異 | 008、011 |
| [023](023-partial-pipeline-fusion.md) | P0 | 優先整條合併，保留必要的管線邊界 | 已在本機驗證整條、局部及多組合併 | 009、021 |
| [024](024-gws-native.md) | P0 | gws 原生支援（含登入），不需原版 | 階段 a 已完成，其餘尚未實作（GitHub [#37](https://github.com/chrischeng-c4/rush/issues/37)） | 022a、022b、022e、022h |
| [025](025-document-clis.md) | P0 後續 | 文件類 CLI：CSV 與 XLSX 讀取 | 規劃完成，尚未實作（GitHub [#66](https://github.com/chrischeng-c4/rush/issues/66)、[#67](https://github.com/chrischeng-c4/rush/issues/67)） | 010 |
| [026](026-gh-glab-native.md) | P0 | gh 與 glab 100% 原生支援（含登入），不需原版 | 規格，進度見 GitHub [#122](https://github.com/chrischeng-c4/rush/issues/122) | 012、013、016、018 |
| [027](027-lighthouse-native.md) | P0 | 內建完整的 Lighthouse CLI（含效能分數），不需 Node.js | 規格，進度見 GitHub [#162](https://github.com/chrischeng-c4/rush/issues/162) | 010 |
| [028](028-git-native.md) | P0 | git 完整原生支援，分階段，最後不需官方 git | 規格，進度見 GitHub [#230](https://github.com/chrischeng-c4/rush/issues/230) | 014、015 |
| [040](040-gcloud-native.md) | P0 | gcloud 完整原生支援，分階段，最後不需原版 | 規格，進度見 GitHub [#391](https://github.com/chrischeng-c4/rush/issues/391) | 017、022c、022h |
| [041](041-cli-crates.md) | P1 | 內建 CLI 各自一個 crate，留在同一個 repo | 設計，進度見 GitHub [#398](https://github.com/chrischeng-c4/rush/issues/398) | 040 階段 1 |
| [029](029-non-utf8-bytes.md) | P0 | 不是 UTF-8 的參數、環境變數與輸出原樣傳遞 | GitHub [#237](https://github.com/chrischeng-c4/rush/issues/237) | — |
| [030](030-guard-sourced-files.md) | P0 | guard 檢查 `source` 的檔案 | GitHub [#245](https://github.com/chrischeng-c4/rush/issues/245) | — |
| [031](031-grep-invalid-bytes.md) | P0 | 內建 `grep` 遇到無效的 UTF-8 時，和 `/usr/bin/grep` 相同 | GitHub [#243](https://github.com/chrischeng-c4/rush/issues/243) | 029 |
| [032](032-guard-reserved-words.md) | P0 | guard 檢查 `coproc`、`repeat` 等保留字後面的命令 | GitHub [#226](https://github.com/chrischeng-c4/rush/issues/226) | 030 |
| [033](033-guard-later-commands.md) | P0 | guard 檢查之後才執行的命令：管線、字串與 here-document | GitHub [#263](https://github.com/chrischeng-c4/rush/issues/263)、[#276](https://github.com/chrischeng-c4/rush/issues/276) | 032 |
| [035](035-guard-variables.md) | P0 | guard 檢查變數的預設值與變數裡的參數 | GitHub [#298](https://github.com/chrischeng-c4/rush/issues/298) | 033 |
| [004](004-small-tools-group-1.md) | P1 | 小工具第一組 | 已完成（`sleep`/`cp`/`date`/`base64`/`timeout`/`tee`/`shasum`） | 008、010 |
| [005](005-xargs-and-awk-subset.md) | P1 | `xargs` 與 `awk` 子集 | 已完成（`src/awk_xargs.rs` + pipeline fusion + guard，`tests/awk_xargs_parity.rs`） | 004、008、010 |
| [006](006-jq-subset.md) | P2 | `jq` 子集 | 已完成（`src/jq.rs` + `gh --jq` 整合） | 008、010 |
| [007](007-file-and-system-state-tools.md) | P2 | 檔案與系統狀態工具 | 已完成（`src/fs_tools.rs` 7 工具 + `ps`/`lsof` 可行性實證、`tests/fs_tools_parity.rs`） | 004、008、010 |
| [008](008-trial-and-rollout.md) | P0 | 試行與推出（步驟 1 在階段 1 之後開始） | 已完成（`src/rollout.rs`、`RUSH_AGENT_COMPARE=1`、`scripts/check-claude-snapshot.sh`、`docs/trial-and-rollout.md`） | 001、002、011 |
| [009](009-pipelines-without-fork.md) | P2 | 無 fork 的 pipeline | 原始版本已完成。後續見 [023](023-partial-pipeline-fusion.md) | 004、005、008、010 |
| [010](010-native-tool-safety.md) | P1 | 原生工具的安全 | 已完成（`panic = "unwind"` + `catch_unwind` + guard） | 008 |
| [011](011-agent-mode-differs-from-zsh.md) | P0 | agent 模式：與 zsh 結果不同的情況（含 bash 呼叫交給 bash） | 已完成（`Flow::NoMatch`、`strcoll`、BOM、`snapshot-bash-`） | — |
| [012](012-gh-foundation.md) | P1 | `gh` 基礎：HTTPS、登入、JSON 輸出 | 已完成（`rush --daemon` `dlopen` `libcurl` HTTP/2 + RAM token） | D4、D5、010（`--jq` 依 006） |
| [013](013-gh-read-commands.md) | P1 | `gh` 讀取命令 | 部分形式已完成（`api` GET/GraphQL query、`issue`/`pr` `--json`、`pr diff`），完整範圍見 [026](026-gh-glab-native.md) | 012 |
| [014](014-git-read-commands.md) | P1 | `git` 讀取命令 | 已完成（`src/git/read.rs` + `dlopen` `libz.1.dylib`） | 008、010 |
| [015](015-git-writes-and-network.md) | P1 | `git` 寫入與網路 | 已完成；`switch`、`checkout`、`worktree remove`、`commit`、`fetch` 暫時交給官方 git（#194）（`src/git/write.rs` + `guard.rs` 寫入防護） | 014、008、010、D4 |
| [016](016-gh-writes.md) | P1 | `gh` 寫入 | 部分形式已完成（`rush --daemon` `gh_write` + `gh api -X DELETE` 防護），完整範圍見 [026](026-gh-glab-native.md) | 012、013 |
| [017](017-gcloud.md) | P1 | `gcloud` | 已完成（`src/gcloud.rs` in-process `config` + `daemon` API/token） | D5、008、010、D4 |
| [034](034-command-history.md) | P1 | 命令歷史：依專案優先、前面空白不存、多行原樣保存、略過重複 | [#307](https://github.com/chrischeng-c4/rush/issues/307) | — |
| [022 Google](022-google-cli.md) | P0 | Google 生態系原生支援 | 五個 CLI 首批已通過本機驗收，後續分批擴充 | 001、010、012、017 |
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
| [018](018-glab.md) | P3 | `glab` | 部分形式已完成（`src/glab.rs` + daemon + guard），完整範圍見 [026](026-gh-glab-native.md) | 012、D5 |
| [036](036-positional-operations.md) | P0 | `${@…}` 與 `${*…}` 逐個參數處理 | GitHub [#350](https://github.com/chrischeng-c4/rush/issues/350) | — |
| [037](037-guard-unknown-forms.md) | P0 | 不認得的請求，以及判斷之後會改變的名稱與參數 | GitHub [#287](https://github.com/chrischeng-c4/rush/issues/287)、[#229](https://github.com/chrischeng-c4/rush/issues/229) | — |
| [038](038-guard-diskutil-read-only.md) | P0 | guard 放行 `diskutil` 的四種唯讀形式 | GitHub [#367](https://github.com/chrischeng-c4/rush/issues/367)、[#375](https://github.com/chrischeng-c4/rush/pull/375) | — |
| [039](039-guard-delete-contains-protected.md) | P0 | guard 拒絕刪除包含家目錄或 Git 專案根目錄的資料夾 | GitHub [#330](https://github.com/chrischeng-c4/rush/issues/330) | — |

文件編號與 GitHub issue 編號各自獨立。[GitHub #4](https://github.com/chrischeng-c4/rush/issues/4) 記錄工作順序及後續合併進度。011 已完成，008 的試行與全面啟用分開決定。

回退的規則見[路線圖第 4 節規則 9](../roadmap.md#4-每個內建命令與回退的規則)。寫入命令的規則見規則 11。

決策見[路線圖第 7 節](../roadmap.md#7-待使用者決定)。D1、D4 和 D5 的 gh 登入方式已有決定。D2 也已決定。D3 的全面啟用時間仍待決定。階段 9 的決策見 [022 Google CLI](022-google-cli.md)。
