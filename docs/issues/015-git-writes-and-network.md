# 015 `git` 寫入與網路

- 狀態：未開始
- 優先級：P1
- 依賴：[014](014-git-read-commands.md)、008（試行）、010（in-process 的安全）、D4（HTTPS，`fetch`、`push` 需要）、路線圖規則 11（寫入的測試與使用者決定）

## 問題

寫入與網路命令會改變 repo、遠端或 index。使用量（2026-12-13，`git` 共 33,394 次）：

| 命令 | 占 `git` 的比例 |
|---|---:|
| `fetch` | 9% |
| `commit` | 6% |
| `push` | 5% |
| `add` | 5% |
| `switch` | 3% |
| `checkout` | 3% |
| `worktree`、`branch`（寫入部分） | 各約 1% |

寫入出錯可能遺失工作、改變遠端，或留下 lock 檔。所以寫入的測試最嚴格。

## 範圍

每個命令在階段 6 內各自完成，每個命令都需要：

1. 在一次性測試 repo（由測試建立，放在暫存目錄）中測試。
2. 使用者對該命令的決定，才在 rush 內執行。
3. 不能接手的形式（例如有 hooks、有簽章、有非字面參數）交給 `git`（回退）。

命令的順序：`add`、`commit`、`switch`、`checkout`、`worktree`、`fetch`、`push`。

## 不在範圍

- 不會寫入的命令（那是 014）。
- 遠端的權限與 credential helper 的設定（由 `git` 與使用者的設定決定；rush 不重新實作）。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] 每個命令：在一次性 repo 中測試，stdout、stderr、結束狀態、repo 的最終狀態（`git status`、`git ls-files --stage`、refs）與 `git` 相同。
- [ ] `fetch`、`push`：在一次性的本機 bare remote（`file://` 路徑）中測試；不對真正的遠端寫入，除非使用者決定。
- [ ] 有 hooks（`.git/hooks`、`core.hooksPath`）時：不接手，交給 `git`；測試驗證。
- [ ] 有簽章設定（`commit.gpgsign`、`tag.gpgsign`）時：不接手，交給 `git`；測試驗證。
- [ ] `index.lock` 存在時：與 `git` 相同的錯誤與結束狀態；測試驗證。
- [ ] 會遺失工作或改變遠端的形式，guard 必須看得到（見下）：`git reset --hard`、`git clean -f`（已在 guard 內），`git push --force`、`git push --force-with-lease`、`git push --delete`、`git push` 的 `:branch` refspec、`git branch -D`、`git checkout -- <路徑>`、`git switch --discard-changes`、`git worktree remove --force` 等，guard 的規則要先由使用者決定（見路線圖規則 5），測試對每一個都要驗證。
- [ ] 每個命令的使用者決定記錄在本 issue。
- [ ] `RUSH_TOOL_STRICT=1` 下，接手的形式不印出 `not an in-process form`。

## 風險

- **hooks**：`pre-commit`、`commit-msg`、`pre-push`、`post-checkout`、`post-merge` 等使用者的 hooks 會執行外部程式。rush 不重新實作 hooks，遇到就交給 `git`。
- **簽章**：`commit.gpgsign` 會呼叫 gpg，可能跳出密碼提示。遇到就交給 `git`。
- **index 與 lock**：寫入要取得 `index.lock`；失敗或被 Ctrl-C 中斷時要釋放，並留下與 `git` 相同的狀態。
- **config**：`user.name`、`user.email`、`user.useConfigOnly`、`core.autocrlf`、`core.hooksPath`、`commit.template` 都會改變結果。
- **`checkout` 的歧義**：`git checkout X` 可能是分支，也可能是路徑。只接手無歧義的形式（例如 `git checkout -b`、明確的 `--`）；其餘交給 `git`。
- **`worktree add`**：會執行 checkout，包括 smudge filter（例如 LFS）。有 filter 時交給 `git`。
- **`fetch`、`push`**：需要 HTTPS（D4）與 credential helper。rush 不讀取或儲存 credential；使用 `git` 已設定的 credential helper，或交給 `git`。
- **改變公開資料**：`push` 會改變遠端。測試環境與正式的 repo 必須分開；正式 repo 的 push 只有在使用者決定後才能在 rush 內執行。
