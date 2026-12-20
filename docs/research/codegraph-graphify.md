# codegraph 與 graphify：對 rush 的意義

研究日期 2026-12-19，議題 [#103](https://github.com/chrischeng-c4/rush/issues/103)。只做研究，沒有改 `src/` 或 `tests/`。

## 結論與建議

**建議 (b)：agent 需要時直接執行原程式，rush 不做任何原生支援。** 這次不需要改程式。也不建議在大量 agent 的環境安裝 graphify 的 `PreToolUse` hook。

| 選項 | 判斷 |
|---|---|
| (a) 不做 | 可以接受。和 (b) 的差別只在有沒有確認過相容性，而確認已在本次做完。 |
| **(b) 直接執行原程式** | **採用。** 五個 CLI 案例在 `rush -c` 與 `zsh -fc` 下的 stdout、stderr、結束狀態相同。 |
| (c) 原生支援部分查詢指令 | 不做。要跟著兩個快速變動的上游維護輸出與 schema，而且沒有任何呼叫次數資料顯示 agent 在用這些指令。 |
| (d) rush daemon 自建圖譜 | 不做。rush 必須維持原命令的輸出，不能把 `grep` 換成圖譜答案，所以除非 agent 改下新指令，節省是 0。 |

主要發現：

1. 在 rush 這個 repo（約 14 萬行 Rust）上，**單次圖譜查詢比 `rush -c 'grep ...'` 花更多 CPU**：codegraph 約 105–150 ms，graphify 約 170–390 ms，rush grep 約 56–80 ms。
2. 圖譜的好處在**輸出較短、直接給出呼叫者名稱與影響範圍**，省的是 agent 的 token 與往返次數。這次沒有量 agent 任務層級的效果（後續量測見 [codegraph-agent-tokens.md](codegraph-agent-tokens.md)，沒有省到 token）。
3. codegraph 的呼叫者結果在抽樣上很接近 grep（562 個呼叫行中找到 555 個），但**不支援 shell**。graphify 支援 shell，但它的圖每個「呼叫者 → 被呼叫者」只留一個行號，要靠它另外執行的 `rg` 補齊。
4. 純程式碼的建索引與查詢都能**在禁網路的 sandbox 中完成**。但 codegraph 遙測預設開啟；graphify 的文件類檔案語意分析會依環境中的 API key 或 AWS 設定自動選外部 LLM。
5. 裝上 graphify 的 Claude Code hook 後，**每次 Bash 呼叫多約 90 ms CPU**（扣掉 shell 基準後）。這正是 AGENTS.md P0 要避免的每次呼叫成本。

## 1. 對象

名稱有很多同名專案。以 GitHub 名稱搜尋，取給 coding agent 用、且星數與維護活動最高者（數字為 2026-12-19 查詢）。

| 專案 | 星數 | 最近 push | 授權 | 備註 |
|---|---:|---|---|---|
| **[colbymchenry/codegraph](https://github.com/colbymchenry/codegraph)** | 80,448 | 2026-12-13 | MIT | 選用。CLI + MCP，本機 SQLite |
| [CodeGraphContext/CodeGraphContext](https://github.com/CodeGraphContext/CodeGraphContext) | 4,496 | 2026-12-16 | MIT | 圖資料庫 |
| [Jakedismo/codegraph-rust](https://github.com/Jakedismo/codegraph-rust) | 938 | 2026-10-12 | 未標示 | GraphRAG |
| [codegraph-ai/CodeGraph](https://github.com/codegraph-ai/CodeGraph) | 193 | 2026-11-15 | Apache-2.0 | |
| [optave/ops-codegraph-tool](https://github.com/optave/ops-codegraph-tool) | 108 | 2026-12-10 | Apache-2.0 | |
| **[Graphify-Labs/graphify](https://github.com/Graphify-Labs/graphify)**（PyPI `graphifyy`） | 162,636 | 2026-12-18 | Apache-2.0 | 選用。CLI + agent skill |
| [TtTRz/graphify-rs](https://github.com/TtTRz/graphify-rs) | 84 | 2026-11-09 | 非標準 | graphify 的 Rust 改寫 |

原始需求寫的是「graphfiy」，判定為 graphify 的筆誤。研究開始時本機 `PATH`、npm 全域、uv 工具清單都沒有這兩者。

量測版本：codegraph 1.6.7（npm）、graphifyy 0.9.131（PyPI，Python 3.12.8）。

## 2. 功能

| 項目 | codegraph | graphify |
|---|---|---|
| 建索引 | `init`、`index`、`sync` | `extract --code-only`、`update`，或在 agent 內用 `/graphify .` |
| 查詢 | `query`、`explore`、`context`、`node`、`callers`、`callees`、`impact`、`implementations`、`affected`、`cycles`、`files`、`status` | `query`、`explain`、`path`、`affected`、`def`、`callers`、`callees`、`chain`、`importers`、`tests`、`outline`、`god-nodes`、`cycles`、`section` |
| 其他 | `serve --mcp`、`daemon`、`ui`、`install`、`upgrade`、`telemetry` | `install`、`watch`、`hook install`、`add <url>`、`clone`、`merge-graphs`、`prs`、`label`、`export` |
| 輸入 | 符號名或一句話 | 符號名或問句 |
| 輸出 | 文字；多數查詢有 `--json` | 文字；部分指令有 `--json`；另有 HTML 與 Markdown 報告 |
| 解析 | tree-sitter（Rust kernel／WASM） | tree-sitter |
| 儲存 | `.codegraph/codegraph.db`（SQLite） | `graphify-out/`（`graph.json`、快取、報告） |
| 更新 | 手動 `sync`；MCP server 有檔案監看；監看不可用時可改裝 git hook | 手動 `update`；`watch`；可選 git hook |
| Rust | 支援 | 支援 |
| Shell | **不支援**（本 repo 的 2 個 `.sh` 沒有進索引） | 支援 `.sh`、`.bash`（本 repo 的 2 個 `.sh` 有函式節點） |
| 其他語言 | README 列出 30 多種 | README 稱約 40 種 |

注意事項：

- 沒有常駐程序時，改檔後兩者都查不到新符號，要先 `sync`／`update`。
- `graphify-out/` 預設是未追蹤檔案，本次量測約 18 MB。要自己加進 `.gitignore`。
- `graphify explain`、`query` 等指令找不到節點時結束狀態為 4，名稱模糊時為 3。

## 3. 與 coding agent 的接法

以下依原始碼整理。**沒有在任何真實設定上執行 `install`、`init` hook 類指令。**

**codegraph**（`codegraph install`，支援 19 種 agent）

- MCP server（stdio），工具清單實測只有 `codegraph_explore` 一個。
- Claude Code：`~/.claude.json` 或 `./.mcp.json`（MCP）、`settings.json`（`mcp__codegraph__*` 自動允許；`UserPromptSubmit` hook，安裝時預設勾選）、`CLAUDE.md`（一段指示）。
- Codex：`config.toml`（MCP）、`AGENTS.md`、可選的 `hooks.json`。
- `UserPromptSubmit` hook 實測一次花約 444 ms CPU，注入約 9 KB 內容。它按使用者提示觸發，不是按工具呼叫。

**graphify**（`graphify install`、`graphify <平台> install`）

- 以 skill 為主：`~/.claude/skills/graphify/SKILL.md`（或專案內），並在 `CLAUDE.md` 註冊。
- `graphify claude install`：`CLAUDE.md` 指示，加上 `.claude/settings.json` 的 `PreToolUse`（`Bash|Grep`、`Read|Glob`）與 `SessionStart`（`compact`）hook。`--strict` 會擋下每個 session 第一次直接讀檔或 Grep。
- Codex：`AGENTS.md` 與 `.codex/hooks.json`（hook 本身是空操作）。
- `graphify hook install`：git `post-commit`、`post-checkout`、`post-merge`、`post-rewrite` hook 與 merge driver。
- MCP server 要另外裝 `graphifyy[mcp]`；README 也推廣託管版 MCP（資料在對方服務上）。

## 4. 隱私

| | codegraph | graphify |
|---|---|---|
| 程式碼建索引與查詢 | 本機，無 LLM | 本機，無 LLM |
| 文件、PDF、圖片 | 不做語意分析 | 送給 agent 的模型，或 headless 時送給偵測到的 LLM 後端 |
| 社群命名 | 無 | `label`、`cluster-only` 可能呼叫 LLM 後端（`--no-label` 或 `GRAPHIFY_BACKEND=none` 關閉） |
| 遙測 | **預設開啟**，送到 `telemetry.getcodegraph.com`：指令與工具名稱、次數、語言、版本、OS、隨機機器 ID。[文件](https://github.com/colbymchenry/codegraph/blob/main/TELEMETRY.md)稱不含程式碼、路徑、符號名 | README 稱沒有遙測；原始碼中沒有找到遙測 SDK 或端點。查詢記錄預設關閉 |
| 其他連線 | MCP server 每天向 GitHub 檢查新版；`upgrade`；安裝器可選填 email 加入候補名單；npm shim 缺平台套件時從 GitHub 下載 | `add <url>`、`clone`；產生的 HTML 在瀏覽器中從 CDN 載入 JS |
| 關閉方式 | `codegraph telemetry off`、`CODEGRAPH_TELEMETRY=0`、`DO_NOT_TRACK=1`、`CODEGRAPH_NO_UPDATE_CHECK=1` | `GRAPHIFY_BACKEND=none`、`--code-only` |

- graphify 的後端自動偵測順序是 Gemini、Kimi、Claude、OpenAI、DeepSeek、Azure、Bedrock、Ollama。**只要環境有 `AWS_PROFILE` 或 `AWS_REGION` 就可能選到 Bedrock**。處理私有程式碼時應明確設 `GRAPHIFY_BACKEND=none`。
- 遙測與連線的描述來自文件與原始碼搜尋，不是網路封包觀察。實測只證明在禁網路、遙測關閉時，建索引、查詢、增量更新與本機 MCP 可以完成。

## 5. 成本

### 條件

- Apple M1 Max，10 核，64 GB，macOS 27.2.1。**量測時機器同時有其他工作**，load average 約 10–90，wall time 波動大，以 CPU time 為主。
- 對象是公開 rush repo 的 commit `8ce7aef`（329 個追蹤檔案）。比較用的 rush 是同一 commit 的 release 版（0.3.1），不連 daemon。
- CPU time 是 `wait4` 的 user + sys。每次都包在 `sandbox-exec`（禁網路、禁寫暫存目錄以外）裡，數字含這層開銷：`rush -c true` 為 12.5 ms。
- 第三方程式只裝在暫存目錄，`HOME` 指向暫存目錄，npm 套件沒有 install hook，Python 套件只裝 wheel。

### 建索引（實測）

| | codegraph | graphify |
|---|---:|---:|
| 完整建索引 CPU（3 次中位數） | 12.6 s | 9.4 s |
| 完整建索引 wall（中位數） | 5.6 s | 4.6 s |
| 峰值 RSS | 約 800 MB | 約 113–154 MB |
| 索引大小 | 40 MB | 18 MB（`graph.json` 5.9 MB、快取 11 MB） |
| 收進的檔案／節點／邊 | 203／6,073／34,952 | 226 個程式檔／6,326／17,784 |
| 改一個檔後更新 CPU（4 次） | 約 1.1 s（wall 約 1.9 s） | 約 2.5 s（wall 約 3.0 s） |
| 沒有改動時更新 CPU（3 次） | 0.40 s | 0.41 s |
| 安裝大小 | 約 295 MB（內含 Node） | 約 118 MB（venv） |

`graphify extract` 不含 `update` 會做的 HTML／報告輸出，兩欄的建索引工作不完全相同。

### 查詢（實測，各 20 次中位數）

符號一是自由函式 `hand_over`，符號二是方法 `run_pipeline`。格式為「CPU ms／輸出 bytes」。

| 問題 | 指令 | `hand_over` | `run_pipeline` |
|---|---|---:|---:|
| 找定義 | rush `grep -rnE 'fn X\b' src tests` | 61／78 | 62／70 |
| | `codegraph query` | 105／226 | 107／116 |
| | `graphify def` | 179／79 | 174／67 |
| | `graphify explain` | 359／661 | 395／732 |
| 找呼叫者 | rush `grep -rnw X src tests` | 61／591 | 76／268 |
| | rush `find … -print0 \| xargs -0 grep -nw X` | 57／591 | 59／268 |
| | `codegraph callers` | 151／186 | 120／144 |
| | `graphify callers` | 207／368 | 214／206 |
| 改動影響範圍 | rush `grep -rnw -B3 -A3` | 73／3,026 | 80／1,201 |
| | `codegraph impact`（深度 2） | 107／244 | 120／253 |
| | `graphify affected`（深度 2） | 368／328 | 367／343 |

「怎麼運作」類的問題：`codegraph explore` 287 ms CPU、12.8 KB（含原始碼）；`graphify query` 407 ms、6.5 KB。grep 沒有對應的單一指令。

grep 的影響範圍只給呼叫行前後文，要知道外層函式和第二層呼叫者還得再查；圖譜指令一次給出。

### 正確性抽查（實測）

隨機取 80 個「名稱唯一、snake_case」的 Rust 函式，以 grep（去掉註解與字串）找出的 562 個呼叫行、95 個呼叫檔案當基準：

| | 呼叫行 | 呼叫檔案 |
|---|---:|---:|
| `codegraph callers --json` | 555／562（另多 4 行，未逐一確認） | 91／95 |
| `graphify callers`，只看圖 | 164／562 | 89／95（以 `graph.json` 的邊計） |
| `graphify callers`，加上 `rg` 補查 | 562／562 | — |

- codegraph 漏的抽樣多為 `self.method()` 或鏈式方法呼叫。
- graphify 只看圖時行數低，主要因為每個呼叫者只列一個呼叫行。
- 這個抽樣**對圖譜有利**：避開了同名函式、trait 動態分派、函式指標與巨集產生的呼叫。這些情況沒有驗證。基準本身是文字比對，不是編譯器結果。

### 常駐程序（實測 codegraph）

- CLI 查詢不留常駐程序。
- `serve --mcp`：每個 client 一個 proxy（RSS 約 72 MB），每個專案一個背景 daemon（約 266 MB，檔案更新後 337 MB）。閒置 10 秒內 CPU 累計沒有增加。第一次查詢 2.5 s，之後約 28 ms（wall）。
- daemon 預設閒置 300 秒後結束；本次設成 15 秒，確認會自行結束。
- 推估（未量測）：100 個同時的 MCP client 光 proxy 就約 7 GB RSS。RSS 含共享頁面，實際獨佔量應較低。
- graphify 查詢指令不需常駐程序。`watch` 與 MCP server 沒有量。

### hook 成本（實測 graphify）

`graphify hook-guard search` 每次約 105 ms CPU、wall 約 140 ms（20 次）；同樣方式執行空 shell 為 17 ms。有沒有圖、命令是 `grep` 或 `ls`，CPU 差別很小。有圖且命令是搜尋時，注入一段提示（每個 session 有次數上限）。它透過 `uvx` 啟動的外掛版本（`hooks/hooks.json`）沒有量。

## 6. 對 rush 的收益估算

依[效能與互動設計原則](../performance.md)：受影響呼叫次數 × 每次可省 CPU。

**已知的呼叫次數**（[路線圖](../roadmap.md)，2026-12-13 前 14 天）：85,976 次 Bash call，`grep` 出現在其中 45%，約 38,700 次。

**沒有的資料**：這些 `grep` 中有多少是在找定義或呼叫者；agent 呼叫 `codegraph`、`graphify` 的次數（本機量測前沒有安裝）。因此只能給上限。

| 情境 | 估算（14 天） |
|---|---|
| (d) 的理論上限：**每一個**含 grep 的 call 都是符號查詢、agent 全部改用圖譜指令、查詢成本降為 0 | 38,700 × 61 ms ≈ 2,400 CPU s（約 170 s／天） |
| (d) 實際：維持 `grep` 原輸出 | 0 |
| (d) 成本：每次編輯後增量更新 | 參照 codegraph 約 1.1 CPU s，要省掉約 18 次 grep 才打平；另有 tree-sitter 相依、多語言解析與正確性的長期維護（rush 目前只相依 `libc`，macOS 上另有 gws 憑證用的 `ring`） |
| (c)：原生重做查詢 | codegraph CLI 啟動加查詢約 100 ms，省下的最多是啟動成本；呼叫次數沒有資料 |
| 對照：在所有專案裝 graphify hook | 85,976 × 約 90 ms ≈ **增加** 7,700 CPU s |

上表除了單次量測值外都是推估。

什麼情況要重新評估：rush 的遙測顯示 agent 開始大量執行這兩個 CLI（例如啟動成本累計進入前幾名），或有任務層級的量測顯示圖譜能明顯減少 agent 的工具呼叫。codegraph 自己的 [benchmark](https://github.com/colbymchenry/codegraph#benchmark-results) 宣稱較少的工具呼叫與 token，同時也寫明 session 結束時留在 context 的內容較多；本次沒有重現。

## 沒有做到或沒有驗證

- 沒有執行任何 LLM 步驟，沒有跑 agent 任務層級的比較。
- 沒有執行兩者的 `install` 與 hook 安裝；設定檔清單來自原始碼。
- 相容性只比對了 `rush -c` 與 `zsh -fc` 的五個 CLI 案例。`rush-agent`／shell shim 下由 agent 觸發的 MCP 與 hook 沒有測。
- 沒有觀察網路封包。
- 只量了一個中小型 Rust repo。大型 repo 上 grep 成本會隨規模成長，結論可能不同。
- 沒有量 graphify 的 `watch`、MCP，以及 codegraph 在大量並行 client 下的行為。

## 來源

- codegraph：[repo](https://github.com/colbymchenry/codegraph)（讀 `main` 的 commit `6b9839f`，比量測用的 1.6.7 發布版新）、[文件](https://colbymchenry.github.io/codegraph/)、[遙測說明](https://github.com/colbymchenry/codegraph/blob/main/TELEMETRY.md)、[npm](https://www.npmjs.com/package/@colbymchenry/codegraph)
- graphify：[repo](https://github.com/Graphify-Labs/graphify)（讀 commit `05849b4`）、[文件](https://docs.graphify.com)、[PyPI](https://pypi.org/project/graphifyy/)
