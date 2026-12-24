# CI

[`.github/workflows/ci.yml`](../.github/workflows/ci.yml) 是唯一的 workflow。ruleset 只要求一個檢查：`gate`。

完整測試只在 macOS 上跑（rush 和 zsh、macOS 系統工具比對）。macOS runner 不夠用，所以有兩個情況不跑它（[#316](https://github.com/chrischeng-c4/rush/issues/316)，維護者 2026-12-25 決定）。

## 何時跑哪些 job

| 觸發 | lint、Linux build | test: macOS | `gate` |
|---|---|---|---|
| 草稿 PR | 跑 | 不跑 | **一定失敗** |
| ready 的 PR（含草稿轉 ready） | 跑 | 跑 | macOS 成功才通過 |
| 合併到 `main`，內容已測過 | 跑 | 不跑 | 通過 |
| 合併到 `main`，其他情況 | 跑 | 跑 | macOS 成功才通過 |
| 手動執行（`workflow_dispatch`） | 跑 | 跑 | 名稱是 `gate (manual)` |

`gate` 的判斷在 [`scripts/ci/gate.sh`](../scripts/ci/gate.sh)：lint 與 Linux build 必須是 `success`；`test: macOS` 也必須是 `success`，唯一例外是 `main` 的 push 且 `plan` job 成功判定「已測過」。其他的 `failure`、`cancelled`、`skipped` 或缺少結果都不通過。`gate` 的 `needs` 裡有腳本不認得的 job 時，它必須是 `success`。`plan` job 失敗時 macOS 照跑，但 `main` 的 `gate` 仍是紅的。測試在 [`tests/ci_gate.rs`](../tests/ci_gate.rs)。

## 草稿 PR

草稿上的紅色 `gate` 是預期的，不代表程式有錯；lint 與 Linux build 的結果要看各自的 job。

要讓草稿跑完整測試，擇一：

- 轉 ready（`pull_request` 的 `ready_for_review` 會啟動完整測試）。
- `gh workflow run ci.yml --ref <分支>`。這只提供測試結果，不會讓 PR 可以合併。

以 `GITHUB_TOKEN` 把 PR 轉 ready 不會啟動 workflow（GitHub 的規定）。這時 `gate` 保持失敗；由使用者轉回草稿再轉 ready，或推一個新 commit。

### 為什麼草稿的 `gate` 要失敗，而不是跳過

GitHub 把跳過的 job 當成通過：「A job that is skipped will report its status as "Success". It will not prevent a pull request from merging, even if it is a required check.」（[GitHub Docs](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/control-jobs-with-conditions)）。

同一個 commit 上可能有多個叫 `gate` 的檢查（草稿那次和轉 ready 那次）。官方文件：「required status checks only evaluate the latest check suite for each workflow」（[Troubleshooting required status checks](https://docs.github.com/en/pull-requests/collaborating-with-pull-requests/collaborating-on-repositories-with-code-quality-features/troubleshooting-required-status-checks)）。

有 `needs` 的 job 要等前面的 job 完成才會建立（這點是在本 repo 觀察到的，文件沒寫），所以轉 ready 後的前十幾分鐘，新的執行還沒有 `gate`。這段時間不能合併，原因分兩種：

- 舊的 `gate` 是紅的（草稿那次）：不論 GitHub 看舊的或新的都不通過。
- 同一個 commit 已經有綠的 `gate`（例如 ready 的 PR 關閉再重開，或 ready → 草稿 → ready）：只靠 GitHub 只評估最新的 check suite（[上面那份文件](https://docs.github.com/en/pull-requests/collaborating-with-pull-requests/collaborating-on-repositories-with-code-quality-features/troubleshooting-required-status-checks)）。

不要對同一個 head 開多個 PR。它們的檢查掛在同一個 commit 上，另一個 ready PR 的綠 `gate` 可能被算進來。

ready 的 PR 轉回草稿（`converted_to_draft`）也會啟動一次執行：它取消還在跑的完整測試，`gate` 變成失敗。再轉 ready 時重新完整測試。

### 手動執行

官方文件寫明 `workflow_dispatch` 的檢查不計入必要檢查（同一頁）。workflow 另外把手動執行的 job 命名為 `gate (manual)`，不依賴這個行為。

## `main`：內容已測過就不重跑

`plan: macOS reuse` job（[`scripts/ci/reuse.sh`](../scripts/ci/reuse.sh)）只在 push 時執行。全部成立才跳過 macOS：

1. push 到 `main`，而且這個 commit 是某一個已合併、base 為 `main`、**head 在本 repo**（不是 fork）的 PR 的合併 commit。
2. 那個 PR head 最後一個 `test: macOS` 檢查是 `success`。
3. 那次執行**實際簽出的 tree** 和 `main` 上這個 commit 的 tree 相同。
4. 這次 push 沒有改 `Cargo.lock`、`Cargo.toml`、`rust-toolchain.toml` 或 `ci.yml`。

任何一步查詢失敗、資料缺少或格式不對，就照跑。直接 push 到 `main` 沒有對應的 PR，所以照跑。

第 3 點比的不是 PR head 的 tree。`pull_request` 的執行簽出的是「head 合併進當時 base」的結果，可能和 head 不同。`test: macOS` 第一步把 `git rev-parse 'HEAD^{tree}'` 寫成標題為 `tested-tree` 的 notice annotation，`plan` 讀回來比。2026-12 的 15 個合併樣本中，head 的 tree 與合併後相同的有 5 個，實際簽出的 tree 相同的有 9 個。

fork 的 PR 可以改自己那次執行的 workflow，寫出任意的 annotation，所以一律不採用。

權限只在 `plan` job 增加：`contents: read`、`pull-requests: read`、`checks: read`。PR 的分支名與標題不會進入 shell。

代價：跳過時同一份內容只測一次，runner 映像在兩次之間的變化也不會在合併當下發現。

## 快取

`main` 不跑 macOS 時，不會寫入新的 macOS 快取。PR 只能讀自己和 base 分支的快取，不能讀其他 PR 的（[GitHub Docs](https://docs.github.com/en/actions/reference/workflows-and-actions/dependency-caching)）。

| 快取 | 大小 | 沒有命中時的代價 |
|---|---|---|
| `rust-cache`（只有相依套件 `libc`、`ring`） | 約 21 MB | 本次沒有量到沒命中的例子；相依套件很少 |
| 比對用的 git 2.54.0 | 約 14 MB | 約 56 秒（n=4） |

2026-12-24 的 40 次 macOS job：中位數 718 秒，其中 `cargo test` 663 秒（編譯約 62 秒），git 快取全部命中。

快取的 key 由上面第 4 點的檔案決定，所以 key 一變，`main` 就照跑並嘗試寫入新快取。超過 7 天沒有讀取的快取會被刪除，超過容量上限也會；PR 讀取 `main` 的快取會讓它保留。

`main` 的快取仍可能不見（被刪除，或該寫入的那次執行失敗）。之後的 PR 各自重建，直到 `main` 上有一次 macOS job 成功，例如 `gh workflow run ci.yml --ref main`。代價如上表，接受，不另外排程。

## concurrency

- PR：同一個 PR 的新執行取消舊的。
- `main` 和手動執行：每次執行自成一組，不取消、不排隊。共用一組時，即使 `cancel-in-progress` 是 false，排隊中的執行仍會被更新的取代。

## 發布前

在要發布的 commit 上完整跑一次，通過後才打 tag：

```sh
gh workflow run ci.yml --ref main
```

手動執行一定跑 macOS，不看 `plan`。執行後確認它的 head commit 就是要發布的 commit。
