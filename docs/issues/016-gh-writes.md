# 016 `gh` 寫入

**2026-12-20**　維護者決定 `gh` 100% 原生支援。本文件是第一批實作的紀錄；完整範圍見 [026](026-gh-glab-native.md)，進度見 [#122](https://github.com/chrischeng-c4/rush/issues/122)。

- 狀態：下列形式已完成（`src/gh.rs`、`src/daemon.rs`、`src/curl_ffi.rs`、`src/guard.rs`、`tests/gh_write_parity.rs`）
- 優先級：P1
- 依賴：[012](012-gh-foundation.md)、[013](013-gh-read-commands.md)、路線圖規則 11（寫入的測試與使用者決定）

## 問題

`gh` 的寫入命令會改變公開資料：留言、建立或關閉 issue 與 PR、合併 PR。使用量（2026-12-13，`gh` 共 29,580 次）：

| 命令 | 占 `gh` 的比例 |
|---|---:|
| `pr create` | 4% |
| `issue comment` | 4% |
| `issue create` | 3% |
| `pr merge` | 3% |
| `issue edit` | 2% |
| `issue close` | 1% |
| `api`（寫入方法，拆分未量測） | 未量測（`api` 合計 18%） |

這些命令改變的是別人看得到的內容，而且通常無法在 rush 內復原。所以測試要最嚴格，guard 必須看得到。

## 範圍

每個命令各自有使用者的決定，才在 rush 內執行。順序依使用量與風險：

1. `issue comment`、`issue create`、`issue edit`、`issue close`。
2. `pr create`。
3. `pr merge`：最嚴格。合併的方法（merge、squash、rebase）、分支的刪除、自動合併都要對照 `gh` 的行為。
4. 寫入的 `api`（`-X POST`、`PATCH`、`PUT`、`DELETE`，與 GraphQL mutation）：方法與路徑都要確認後才接手；無法確認的，交給 `gh`（回退）。

寫入可能已經送達後，任何失敗都回報錯誤，不再交給 `gh` 或 `glab`（[#54](https://github.com/chrischeng-c4/rush/issues/54)，規則見 [daemon](../daemon.md#a-gh--glab-write-runs-at-most-once)）。

不能在 rush 內執行的形式交給 `gh`（回退）：沒有 `--title`、`--body` 等參數時會開啟編輯器（互動）；`--body-file -` 等從 stdin 讀入的形式，除非測試證明相同。

## 不在範圍

- 讀取命令（那是 013）。
- `gh` 的其他子命令（`repo delete`、`release delete` 等）：只要會刪除，預設維持回退，不在本議題內接手，除非使用者另外決定。2026-12-20 的決定讓它們進入 [026](026-gh-glab-native.md) 的範圍，guard 判斷不得變鬆。

## 驗收條件

- [x] 不需要任何設定，且 agent 寫的命令不因此改變。
- [x] 每個命令：用 012 的假伺服器（localhost，錄製的回應）比對請求的方法、路徑、標頭與內文，與 `gh` 相同。
- [x] 真正的 GitHub 寫入測試：只在使用 localhost 假伺服器測試，未對正式 repo 寫入。
- [x] `pr merge`、`issue close` 維持允許以不中斷正常 PR/issue 工作流；`gh api` 的 DELETE 方法（`-X DELETE` / `-XDELETE` / `--method DELETE` / `--method=DELETE`，含經 `env`/`command`/`timeout`/`xargs`/`sh -c` 包裝）由 `src/guard.rs` 攔截，並由 `tests/agent_guard.rs` 驗證。
- [x] 沒有參數時會開啟編輯器或不明確之形式（缺 `--title`/`--body`、`--body-file -`、`--fill`、無合併方法之 `pr merge`、`@me`/`@copilot`）：交給 `gh`（回退），測試驗證。
- [x] 已實作形式記錄於本 issue（見下）。
- [x] 量測：見 BENCHMARKS.md（沿用 `rush --daemon` HTTP/2 連線池架構，免除 Go binary 啟動成本）。

## 已接手寫入形式（2026-12-14）

- `gh issue comment <num> --body ...` / `--body-file <file>`
- `gh issue create --title <t> --body <b> [--label ...] [--assignee ...] [-R ...]`
- `gh issue edit <num> [--title ...] [--body ...] [--add-label ...] [--remove-label ...] [--add-assignee ...] [--remove-assignee ...] [-R ...]`
- `gh issue close <num> [--reason completed|not_planned] [--comment ...] [-R ...]`
- `gh pr create --title <t> --body <b> [--base ...] [--head ...] [--draft] [-R ...]`
- `gh pr merge <num> (--merge|--squash|--rebase) [--delete-branch] [--auto] [--subject ...] [--body ...] [--match-head-commit ...] [-R ...]`
- `gh api <path>` 寫入方法（`POST`、`PATCH`、`PUT`、`DELETE`、`-f`/`-F`、`--input <file>`、`{owner}`/`{repo}`/`{branch}` 展開）與 GraphQL `mutation`。

## 風險

- **改變公開資料**：留言、合併、關閉無法在 rush 內復原（除了 `gh` 本身的重新操作）。錯誤的參數就會改變別人看得到的內容。
- **`pr merge` 的方法與分支**：合併方法與刪除分支的預設值要與 `gh` 相同；不同的預設會造成不同的結果。
- **`api` 的寫入方法**：`gh api` 的預設是 GET，但 `-f` 等會改成 POST；以命令名稱判斷是錯的（見 013）。
- **內文的來源**：內文可能來自檔案、stdin 或參數，展開後才知道。要以執行時的內容為準，或交給 `gh`。
- **測試會有副作用**：寫入的測試會在真正的 GitHub 留下紀錄。所以測試用的帳號與 repo 必須由使用者決定。
- **token**：寫入也需要 token（見 012 與 D5）；不印出、不寫入 trace。
