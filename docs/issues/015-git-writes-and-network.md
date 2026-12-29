# 015 `git` 寫入與網路

- 狀態：已完成（`src/git/write.rs`、`src/guard.rs`、`tests/git_write_parity.rs`、`tests/agent_guard.rs`），其中五個命令[暫時交給官方 git](#暫時交給官方-git194)
- 優先級：P1
- 依賴：[014](014-git-read-commands.md)、008（試行）、010（in-process 的安全）、D4（HTTPS，`fetch`、`push` 需要）、路線圖規則 11（寫入的測試與使用者決定）

> 2026-12-23 起 `git` 的目標是完整原生支援，範圍與階段見 [028](028-git-native.md)。本文件記錄已完成的部分，以及五個暫停命令的恢復條件。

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
3. 不能接手的形式（例如有 hooks、有簽章、有非字面參數）直接交給 `git`，無須為此回到 zsh 或 bash。

命令的順序：`add`、`commit`、`switch`、`checkout`、`worktree`、`fetch`、`push`。

## 不在範圍

- `git rm` 由原生 Git 執行。一般形式同時移除工作區檔案與 index 項目，`--cached` 保留工作區檔案。`-f` 可能捨棄未提交的修改。這些形式不套用 [Rush 對直接 `rm` 的垃圾桶規則](../../README.md#guard)。
- 不會寫入的命令（那是 014）。
- 遠端的權限與 credential helper 的設定（由 `git` 與使用者的設定決定；rush 不重新實作）。

## 驗收條件

- [x] 不需要任何設定，且 agent 寫的命令不因此改變。
- [x] 每個命令：在一次性 repo 中測試，stdout、stderr、結束狀態、repo 的最終狀態（`git status`、`git ls-files --stage`、refs、`git fsck --full`）與 `git` 相同。
- [x] `fetch`、`push`：在一次性的本機 bare remote（`file://` 與本機路徑）中測試；不對真正的遠端寫入，SSH/HTTPS/credential helper 交給 `git`。
- [x] 有 hooks（`.git/hooks`、`core.hooksPath`）時：不接手，交給 `git`；測試驗證。
- [x] 有簽章設定（`commit.gpgsign`、`tag.gpgsign`、`-S`/`--gpg-sign`）時：不接手，交給 `git`；測試驗證。
- [x] `index.lock` 存在時：與 `git` 相同的錯誤與結束狀態（exit 128）；測試驗證。
- [x] 會遺失工作或改變遠端的形式，guard 必須看得到（已實作於 `src/guard.rs`，並在 `tests/agent_guard.rs` 與 `tests/git_write_parity.rs` 驗證）：`git reset --hard`、`git clean -f`、`git push --force` / `-f` / `--force-with-lease` / `--delete` / `-d` / `:branch` refspec、`git branch -D` / `--delete --force`、`git push --mirror` / `--prune` / `+refspec`、`git checkout -- <路徑>` / `-f` / `--force`、`git switch --discard-changes` / `-f` / `--force`、`git worktree remove --force` / `-f`。長選項的縮寫（git 接受唯一的前綴，例如 `--mirr`、`--del`）視同完整的選項。例外：以完整分支名稱和完整 commit id 限定的 `--force-with-lease` 會放行，見 [README](../../README.md#guard)（[#225](https://github.com/chrischeng-c4/rush/issues/225)）。
- [x] 實作形式與範圍記錄於本 issue（見下）。
- [x] `RUSH_TOOL_STRICT=1` 下，接手的形式不印出 `not an in-process form`。

## 暫時交給官方 git（[#194](https://github.com/chrischeng-c4/rush/issues/194)）

原生寫入有會遺失資料或結果不同的已知問題（研究見 [native-git](../research/native-git.md)）。維護者 2026-12-21 決定：修好並測過之前，下列命令的所有形式都執行官方 git，每個命令各自恢復。

| 命令 | 恢復原生前要完成 |
|---|---|
| `switch`、`checkout` | [#189](https://github.com/chrischeng-c4/rush/issues/189)、[#48](https://github.com/chrischeng-c4/rush/issues/48) 已修正（見 [`switch` 的寫入順序](#switch-的寫入順序48)）；還要由維護者決定是否啟用。有未提交的修改或已暫存的檔案時交給官方 git，由它列出這些檔案 |
| `worktree remove` | [#189](https://github.com/chrischeng-c4/rush/issues/189)（已合併） |
| `commit` | [#49](https://github.com/chrischeng-c4/rush/issues/49) 已修正（見 [`commit` 的訊息](#commit-的訊息49)）；還要完成 [#50](https://github.com/chrischeng-c4/rush/issues/50)、[#51](https://github.com/chrischeng-c4/rush/issues/51)，處理[其他差異](#啟用-commit-前還有的差異)，並由維護者決定是否啟用 |
| `fetch` | [#52](https://github.com/chrischeng-c4/rush/issues/52) |

- `add`、`push`、`worktree add`、`worktree list` 和讀取命令仍由 rush 執行。guard 在這個判斷之前，不受影響。
- 判斷在 `src/git/mod.rs` 的 `left_to_git`，在讀取 repo 之前，所以寫入只由官方 git 執行一次。`RUSH_TOOL_STRICT=1` 時回 125，不執行。`rush --agent-coverage` 把這些形式列為 `external`。
- 恢復一個命令：完成表中的項目，從 `left_to_git` 和 `tests/common/mod.rs` 的 `git_left_to_git` 移除它，並更新這張表。`git_write_parity`、`git_write_paths`、`git_racy` 會再次測到原生實作。停用期間，原生實作只由 `src/git/mod.rs` 的單元測試執行；`git_write_parity` 中 `commit` 遇到 hook、`gpgsign`、`core.hooksPath` 回 125 的檢查也不能證明原生有偵測到它們。`tests/git_left_to_git.rs` 的案例在恢復時改為要求原生執行並保留和官方 git 的比對，不要刪除。

## 已接手形式與防護（2026-12-14）

`commit`、`switch`、`checkout`、`worktree remove`、`fetch` 目前停用，見上一節。

- `add`：明確字面一般檔案路徑，寫入 loose blob 並以 `index.lock` + `rename` 原子更新 `.git/index` v2。
- `commit`：`-m <msg>`（單一或多個 `-m`，清理方式見[下文](#commit-的訊息49)）、`--allow-empty`、`--no-verify`、`-q`；建構 canonical tree 與 commit 物件並原子更新 ref 與 reflog。
- `switch` / `checkout`：明確無歧義形式（`switch <branch>`、`switch -c <new>`、`checkout -b <new>`），先驗證 index 與 worktree 乾淨且無 untracked 衝突，全部成功或全部不動，見[下文](#switch-的寫入順序48)。
- `worktree`：`worktree list`、`worktree add <path> <branch>`、`worktree add -b <new> <path>`、`worktree remove <path>`（無 `--force`）。
- `fetch` / `push`：本機 `file://` / bare repo 路徑之 object 複製、fast-forward 檢查（非 fast-forward 傳回相同錯誤與 exit 1）、`FETCH_HEAD` 與原子 ref 更新。
- 寫入與刪除只在工作目錄內：`switch`、`worktree add`、`add` 經過的每一層都必須是真的目錄（不是 symlink），新檔案的位置不能已有任何項目（包括懸空的連結）；路徑含 `.git`（不分大小寫）時也交給 `git`。
- `add`：新檔案依 git 的所有 ignore 來源判斷（全域 excludes 檔、`info/exclude`、每一層 `.gitignore`），不分大小寫。只讀簡單的規則（名稱、`*` 加後綴、開頭或結尾的 `/`）；其他規則交給 `git`。
- `push`：只在目的地與 refspec 不受其他設定影響時接手；有 `pushurl`、`pushRemote`、`remote.pushDefault`、`insteadOf`、`pushInsteadOf`、`remote.<name>.push`、多個 URL、`push.*`（`push.default=simple` 除外），或不指定 refspec 而分支沒有同名的 upstream 時，交給 `git`。
- `file://` URL 含 `%`（[#290](https://github.com/chrischeng-c4/rush/issues/290)）：在寫入任何東西之前交給 `git`。git 會解碼 `file://` URL 的 `%XX`，所以 `file:///…/p%41.git` 是 `pA.git`；兩個資料夾都存在時，不解碼就會推到錯的 repo，而訊息看不出來。git 2.54.0 有不解碼的形式（`%zz`、`%00`、結尾不足兩位），rush 不自己分辨，一律交出去。一般路徑（`/…/p%41.git`）git 不解碼，仍由 rush 執行。`fetch` 用同一個判斷；`pull`、`clone`、`ls-remote` 沒有原生實作。
- remote 資料夾本身是 repo、裡面又有 `.git`（[#302](https://github.com/chrischeng-c4/rush/issues/302)）：在寫入任何東西之前交給 `git`。git 先看 `<路徑>/.git`，可用時用它而不是外層，所以先看外層會推到另一個 repo，訊息卻一樣。`.git` 可以是 repo、symlink 或 `gitdir:` 檔案，也可能是壞的（git 依情況改用外層或失敗），rush 不自己分辨，只要有這個項目就交出去。`fetch` 用同一個判斷。其他 remote 的成本不變，只有外層是 repo 時多一次 `lstat`。
- remote 的相對路徑：`push` 和 `fetch` 從工作目錄最上層解析，和 git 相同，不用 rush 行程自己的 cwd。兩者在 `git -C` 之後不同；用行程 cwd 會推到另一個同名的 repo。空字串的 URL，以及沒有工作目錄（bare）時的相對路徑，交給 `git`。
- `.git/remotes/<名稱>` 與 `.git/branches/<名稱>`（[#303](https://github.com/chrischeng-c4/rush/issues/303)）：沒有 `remote.<名稱>.url` 而 common dir 裡有這兩個檔案之一時，git 用檔案裡的 URL，rush 不讀這兩種格式，在寫入前交給 `git`，即使工作目錄有同名的資料夾。只有單一段的名稱（不含 `/`、不是 `.` 或 `..`）才有這兩種檔案，成本是沒設定 URL 時多兩次 `lstat`。`fetch` 用同一個判斷。
- remote repo 不完整（[#312](https://github.com/chrischeng-c4/rush/issues/312)）：git 認定是 repo 的條件比「有 `HEAD` 檔案和 `objects` 資料夾」多，不符合時它改用下一個候選路徑（例如 `<路徑>.git`）或失敗。rush 只在 `refs` 是資料夾、`HEAD` 是指向 `refs/` 的 symref 或 object id 時接手，其他情況在寫入前交給 `git`，不自己找下一個候選。remote 裡有 `commondir` 檔案時也交給 `git`，因為它的 refs 與設定在別的資料夾。
- 推送的目標另有下列情況，都在寫入任何東西之前交給 `git`：
  - URL 或路徑以 `~` 開頭（git 展開成 home），或以空白開頭（git 會略過設定值開頭的空白）。
  - 設定裡有 `remote./…`（git 印警告並忽略名稱以 `/` 開頭的 remote 設定）。
  - 設定檔裡有沒帶值的 `url`，或不在行尾的 CR。git 對前者失敗，對後者保留 CR。這兩項在讀設定檔時判斷，所以所有原生 git 命令都交出去。
  - `GIT_CONFIG_GLOBAL`、`GIT_CONFIG_SYSTEM`、`XDG_CONFIG_HOME`、`HOME` 是相對路徑。git 從工作目錄最上層讀，rush 會從行程的 cwd 讀。在讀設定檔時判斷，所有原生命令都交出去。
  - `.git/HEAD` 是指向尚未存在分支的 symlink。git 認得這個 repo，所以 rush 不往上找，所有原生命令都交出去。
  - 本機 repo 的 `HEAD` 無效或沒有 `refs/`。git 略過這樣的 `.git`，改用上層的 repo 與它的 remote。
  - `HOME`、`XDG_CONFIG_HOME`、`GIT_CONFIG_GLOBAL`、`GIT_CONFIG_SYSTEM`、`GIT_CONFIG_NOSYSTEM` 是 rush 啟動時有、之後被 `unset` 的變數。rush 讀設定時仍會看到舊值，可能漏掉 `insteadOf`。
  - 分支有多個 `branch.<名稱>.remote` 或 `merge`（不指定 refspec 時 git 拒絕推送）。
  - bare repo 且設定了 `safe.bareRepository`（`all` 除外），git 可能拒絕使用。
- 還沒處理的差異：rush 目前仍只讀 `/etc/gitconfig`，尚未讀取 `PATH` 上那個 git 實際載入的系統設定（Apple git 的 `<dev>/usr/share/git-core/gitconfig` 與 `/etc/gitconfig`、Homebrew git 的 `/opt/homebrew/etc/gitconfig`），裡面的 `insteadOf`、`pushInsteadOf` 或 `remote.*` 會改變目標；規格與黑箱依據見 [014 的系統設定（#328）](014-git-read-commands.md#系統設定328)。remote 內容損壞（懸空的 ref、壞掉的 `packed-refs`）或設定值不合法時，git 拒絕寫入，rush 可能仍寫到同一個 repo。
- `push` 的 ref 名稱（[#228](https://github.com/chrischeng-c4/rush/issues/228)）：rush 只把本機的 `refs/heads/<來源>` 推到 remote 的 `refs/heads/<目的地>`。git 還會在其他位置找這兩個名稱、跟隨 symref、拒絕某些更新，並寫 remote 的 reflog。下列情況都在寫入任何物件或 ref 之前交給 `git`：
  - 來源或目的地以 `refs/` 開頭。
  - 同一個名稱也在 `refs/<名稱>`、`refs/tags/<名稱>`、`refs/remotes/<名稱>` 或 `refs/remotes/<名稱>/HEAD`（來源看本機，目的地看 remote）。例如同名的 tag，或 remote 已有 `main` 時的 `main:heads/main`。
  - 來源或目的地的分支是 symref。
  - remote 已有的分支名稱和目的地衝突，例如已有 `a/b` 時推 `a`，或只有大小寫不同（`main` 與 `MAIN`、`Main/x`）。來源的大小寫也要和實際的分支相同。
  - 名稱含非 ASCII 字元。git 依 `core.precomposeUnicode` 轉換後才使用。
  - remote 有 linked worktree（git 拒絕更新正在使用的分支）或 `logs` 目錄、啟用 `core.logAllRefUpdates`，或設定了 `core.sharedRepository`、任何 `receive.*` 或 `transfer.*`。全域設定也算。remote 自己設定了 `core.worktree` 時也是，因為 git 會印警告。
- `push` 的其他條件：remote 有 `post-update` 或 `reference-transaction` hook、本機有 `reference-transaction` hook、設定了 `protocol.allow` 或 `protocol.<名稱>.allow`、本機是 shallow clone 或有 `git replace` 與 grafts，以及不在工作目錄最上層而 remote 是相對路徑（git 從最上層算起），都交給 `git`。
- 所有含 hooks、`core.hooksPath`、`hook.*`、`gpgsign`、`core.autocrlf != false`、`filter.*`、`commit.template`、風險 `.gitattributes` 或進行中 merge/rebase 之形式皆在任何 I/O 前透明回退系統 `git`。

## 設定檔中的 hook（[#331](https://github.com/chrischeng-c4/rush/issues/331)）

git 2.54 允許在設定檔中以 `hook.<名稱>.command` 與 `hook.<名稱>.event` 定義 hook。下列事件對照皆在一次性本機 repo 與本機 bare remote 上，以官方 Apple Git 2.54.0 黑箱實測取得（未閱讀官方原始碼、腳本、測試或範本）。

| 命令 | 實測會觸發的 event（Apple Git 2.54.0） | rush 處理方式 |
|---|---|---|
| `add` | `post-index-change`（即使目標檔案已是乾淨的已追蹤檔仍會觸發 1 次） | 偵測 `hook.*`、`core.hooksPath`、`post-index-change` 檔案，寫入前交官方 `git` |
| `commit`（停用中） | 一般：`post-index-change`、`pre-commit`、`prepare-commit-msg`、`commit-msg`、`reference-transaction`、`post-commit`；`--no-verify`：`post-index-change`、`prepare-commit-msg`、`reference-transaction`、`post-commit`（自動維護啟動時另含 `pre-auto-gc`） | 偵測 `hook.*`、`core.hooksPath` 與上述檔案（一般與 `--no-verify` 皆含 `post-index-change` 與 `reference-transaction`） |
| `switch <branch>`（停用中） | `post-index-change`、`reference-transaction`、`post-checkout` | 偵測 `hook.*`、`core.hooksPath` 與上述檔案 |
| `switch -c` / `checkout -b`（停用中） | `reference-transaction`、`post-checkout` | 沿用 `switch::is_for_git` 偵測 `hook.*`、`core.hooksPath` 與上述檔案 |
| `worktree add`（各形式） | `reference-transaction`、`post-index-change`、`post-checkout`（含既有分支、`-b`、`-B`、`-d`、推導分支名） | 偵測 `hook.*`、`core.hooksPath` 與上述檔案，建立任何目錄或 ref 前交官方 `git` |
| `worktree remove`（停用中） | index 需要 refresh 時觸發 `post-index-change` | 偵測 `hook.*`、`core.hooksPath`、`post-index-change` 檔案 |
| `worktree list` | 無 | 維持原生 |
| `fetch`（停用中） | `reference-transaction`（即使已是最新仍會觸發；自動維護啟動時另含 `pre-auto-gc`） | 偵測 `hook.*`、`core.hooksPath`、`reference-transaction` 檔案 |
| `push` | 本機：`pre-push`、`reference-transaction`（即使已是最新仍會觸發）；本機 bare remote（有更新且未被 `pre-push` 拒絕）：`pre-receive`、`update`、`reference-transaction`、`post-receive`、`post-update`（若遠端 `receive.*` 設定另有 `proc-receive`） | 本機與遠端皆偵測 `hook.*`、`core.hooksPath` 與對應 hook 檔案；產生任何效果前交官方 `git`（遠端非 bare 記 `state`，遠端 `core.hooksPath` 記 `config-hooks-path`，其餘 hook 記 `hook`） |
| `status` | 只有寫回/更新 index 時觸發 `post-index-change`（`GIT_OPTIONAL_LOCKS=0` 或已穩定乾淨的 index 不觸發） | 在 `Refresh::write` 偵測 `hook.*`、`core.hooksPath`、`post-index-change` 檔案；不需寫回時維持原生 |
| `diff` | 比對工作目錄的形式（`git diff`、`git diff <rev>`）會 refresh stat-dirty index 並觸發 `post-index-change`（即使 `GIT_OPTIONAL_LOCKS=0` 仍會觸發）；`--cached` 與兩個 rev 的 tree diff 不觸發 | 比對工作目錄的形式偵測 `hook.*`、`core.hooksPath` 與可執行的 `post-index-change` 檔案（分別記 `hook` 與 `config-hooks-path`），即使 `GIT_OPTIONAL_LOCKS=0` 仍於任何效果前交官方 `git`；`--cached` 與兩個 rev 的 tree diff 維持原生 |
| 純讀取命令（`rev-parse`、`ls-files`、`ls-tree`、`branch`、`show`、`log`、`grep`） | 無 | 維持原生 |

**偵測與回退規則：**

- **涵蓋所有設定來源：** 系統、全域（`GIT_CONFIG_GLOBAL`、`$XDG_CONFIG_HOME/git/config`、`$HOME/.config/git/config`、`$HOME/.gitconfig`）、repo、已展開的 `include`／`includeIf`、以及 `push` 讀取的本機 bare remote 設定，在 `GitConfig::finalize` 檢查 `k.starts_with("hook.")` 並設為 `has_hook_config`。
- **語法邊界：** 2.54.0 實測 `[hook "x"]`、`[HOOK "X"]`、`[hook.x]`、`[hook]`（無 subsection）都會觸發 hook，且有 `hook.x.event` 無 `hook.x.command` 時以狀態 128 停止；`k.starts_with("hook.")` 一併攔截。
- **其他來源既有的提前回退：** 命令列 `-c` 以 `global-option` 回退；`extensions.worktreeConfig=true`（`git config --worktree`）以 `config-extensions` 回退；未展開的 `include`／`includeIf` 以 `config-include` 回退；一般 linked worktree 繼承的 repo `hook.*` 以 `hook` 回退。
- **不洩漏、不重試：** 固定記錄原因名稱（`hook`、`config-hooks-path` 等），絕不記錄 hook 名稱、event 或 command 內容。所有判斷在任何寫入或呼叫前完成；被 `pre-push` 拒絕時目的 ref 與物件庫不變；hook 執行次數完全交由官方 `git` 決定（`pre-push` 1 次、`reference-transaction` 與 `post-index-change` 依官方階段與次數）。
- **無 hook 對照組：** 沒有 `hook.*` 時 `GitConfig::finalize` 只多一個 `k.starts_with("hook.")` 檢查，維持原本路由。

## 持有 lock 時收到 signal（[#197](https://github.com/chrischeng-c4/rush/issues/197)）

原生寫入的 `index.lock` 和 `<ref>.lock` 原本只靠 `Drop` 刪除，行程被 signal 終止時 `Drop` 不執行，lock 會留下來擋住之後的 git。實作在 `src/git/lock.rs`。

- **只在持有 lock 的期間處理 `SIGTERM`、`SIGINT`、`SIGHUP`。** 取得第一個 lock 時安裝 handler，放掉最後一個時還原。不拿 lock 的命令沒有多做任何事。
- **只接手原本是預設處置（`SIG_DFL`）的 signal。** 只有這時 signal 會終止 rush。被忽略（`trap '' TERM`、`nohup`、背景工作的 `SIGINT`）時行程不會結束；有 `trap` 時 rush 只記下 signal，命令做完後才跑 trap。兩者的 lock 都照正常流程釋放，原本的 handler 不動。互動 shell 不走原生 git；子程序的 signal 處置由啟動子程序的程式設定，持有 lock 期間不啟動子程序。
- **只刪本行程建立的 lock。** 建立時記下路徑和檔案的 device、inode，並在放掉 lock 前保持檔案開啟，inode 不會被別的檔案重用。handler 和正常的 `Drop` 都先比對，路徑上是別的檔案就不動。比對和 `unlink` 之間沒有原子操作，這個空窗和「別人刪掉這個仍在使用的 lock 又建立新的」要同時發生才有影響。
- **結束狀態和沒有處理時相同。** handler 刪完 lock 後把處置改回 `SIG_DFL`，再 `raise` 同一個 signal，行程仍然是被 signal 結束。
- **handler 只用 async-signal-safe 的呼叫**（`lstat`、`unlink`、`signal`、`raise`）。路徑在取得 lock 時就轉成 C 字串，handler 不配置記憶體、不拿鎖。
- **建立和登記之間擋下這三個 signal**，避免 lock 已經建立、handler 還不知道。
- `status` 寫回 index 時照舊擋下所有 signal（[014](014-git-read-commands.md)），這三個 signal 在 lock 移除後才送達。
- **`SIGKILL`、當機和斷電無法處理**，lock 會留下，和官方 git 相同。`SIGQUIT` 等其他 signal 也不處理。
- 清掉的只有 lock 檔。已寫入的 loose object、`worktree add` 做到一半的目錄不在此範圍。

測試在 `tests/git_lock_signal.rs`。debug build 可用 `RUSH_TEST_LOCK_PAUSE=<目錄>` 讓 rush 在取得 lock 後停住（release build 沒有這段）。寫不出 `<目錄>/ready` 時，rush 在 stderr 說明並繼續執行，不停住。測試等不到 lock 時，在失敗訊息裡附上暫停目錄、lock、子行程的狀態與堆疊、stderr，然後停掉子行程（[#315](https://github.com/chrischeng-c4/rush/issues/315)）。

## `switch` 的寫入順序（[#48](https://github.com/chrischeng-c4/rush/issues/48)）

原本的實作先刪除檔案、再逐一寫入，任何一步失敗就把只做一半的工作目錄交給官方 git。現在 `git switch <既有分支>` 不是全部完成，就是工作目錄、index、`HEAD` 都不變。實作在 `src/git/write/switch.rs`。

**順序：**

1. 取得 `index.lock`，之後才讀 `HEAD` 和 index，檢查全部路徑。不能接手的情況在這裡交給官方 git。
2. 取得 `HEAD.lock`。
3. 把所有新內容寫到 git 目錄裡的 `rush-switch-<pid>/`。讀不到物件時交給官方 git，此時工作目錄還沒有改變。
4. 改工作目錄，檔案只用 rename：舊檔案移到 `rush-switch-<pid>/`，新檔案移到定位。每一步都記下來。
5. 新的 index 也先寫在 `rush-switch-<pid>/`，用 rename 換掉舊的，再換掉 `HEAD`。
6. 寫 reflog，刪除 `rush-switch-<pid>/`，最後放掉 `index.lock`。

`index.lock` 從頭持有到完成或還原結束，其他 git 不會在切換途中寫入。不需要 lock 的命令（例如 `git status`）仍可能讀到中間的狀態。所以新的 index 不經過 lock 檔寫入。

**失敗。** 第 3 步的寫入錯誤、第 4、5 步的任何錯誤和 rush 本身的 panic，都依記錄反向還原，再回報錯誤（128）。不交給官方 git，也不重跑（[028](028-git-native.md#43-交給官方-git-的規則)）。還原後的檔案是原本的檔案，不是重寫的內容。放不回去的檔案（例如同時有別的程式在原處建立了檔案）留在 `rush-switch-<pid>/`，錯誤訊息列出位置。

**不蓋掉別人的修改。**

- 新檔案用「目的地已存在就失敗」的 rename 放置（macOS 的 `RENAME_EXCL`；其他系統是先檢查再 rename，中間有很短的空窗）。
- 舊檔案移走後再比對一次 inode、大小、修改時間和權限，和檢查時不同就還原。還原時移走新檔案也同樣比對。
- 每次移動前重新確認上層都是真的目錄，不是 symlink，還原時也一樣。
- 新 index 的修改時間設成取得 `index.lock` 的時間。git 只比對到秒，並且只對不早於 index 的檔案比對內容。這樣切換期間才發生、大小又相同的修改不會被當成沒有變更。

**交給官方 git 的情況**（都在改變任何檔案之前判斷）：

- index 或工作目錄有修改；要寫入的位置已經有東西，包括未追蹤或被忽略的檔案、懸空的 symlink；檔案和資料夾互換；兩個版本中有 symlink 或 submodule。
- 不分大小寫的檔案系統上會碰在一起的名稱。判斷時不看檔案系統，只要有變動的路徑只差大小寫就交出去。
- 目錄或檔案不能寫（權限或 `chflags uchg`），或和 git 目錄不在同一個磁碟區；`logs/HEAD` 不能寫。官方 git 在目錄不能寫時仍會切換分支，留下警告和沒有更新的檔案。
- 分支已在另一個 worktree 使用；有同名的 tag、其他 ref 或 git 目錄裡的檔案；沒有設定身分。
- `.gitattributes` 有變動，或會改變內容的規則，包括未追蹤的 `.gitattributes`；有全域的 `~/.config/git/attributes`。
- `reference-transaction`、`post-index-change` 或 `post-checkout` hook，或設定檔中的 `hook.*`；`core.sparseCheckout`、`core.sharedRepository`、`git replace`。
- 有 `SQUASH_MSG`、`MERGE_MSG`、`MERGE_MODE`、`MERGE_RR` 或 `AUTO_MERGE`：官方 git 切換時會刪除它們。
- 目標分支有 upstream 而且沒有 `-q`：官方 git 會多印一行和 upstream 的差距。

**signal。** 第 3 步起擋下 `SIGINT`、`SIGTERM`、`SIGHUP`，每一步之前檢查。會終止 rush 的 signal 讓它先還原，再照常被 signal 結束；有放不回去的檔案時，先印出位置。被忽略或有 `trap` 的 signal 不影響執行。`SIGKILL`、當機和斷電無法處理：可能停在第 4 步的中間，`index.lock` 和 `rush-switch-<pid>/` 會留下；換掉的都是已提交的內容，可以從物件庫取回。之後的切換不使用也不刪除留下的資料夾。

**和官方 git 的差異：**

- `HEAD.lock` 已存在時，官方 git 先換好工作目錄和 index 才失敗，`HEAD` 留在原分支。rush 印出相同的錯誤和狀態（128），但什麼都不改。這是刻意的。
- 事先看不出來的失敗，rush 還原並回 128，官方 git 會切換並回 0：ACL 禁止刪除，以及兩個名稱只差 Unicode 正規化。
- 新檔案在 git 目錄建立再移到定位，不會繼承目標資料夾的 ACL。還原時重建的空資料夾只有原本的權限，沒有 ACL 和 xattr。
- 沒有檢查系統層級的 `gitattributes`（git 安裝目錄的 `etc/`）。

`switch -c` 和 `checkout -b` 不動工作目錄。它們先取得 `HEAD.lock` 才建立分支；拿不到就交給官方 git。

測試在 `src/git/write/switch_tests.rs`，因為命令停用時無法從命令列執行原生實作。測試在每一步各注入一次錯誤和一次 signal，並和官方 git 比對。

## `commit` 的訊息（[#49](https://github.com/chrischeng-c4/rush/issues/49)）

訊息的每個位元組都會影響 commit hash。以下規則是在一次性 repo 中觀察官方 git 2.54.0 的輸入和輸出得到的。實作在 `src/git/write.rs` 的 `clean_message` 和 `cmd_commit`。

**清理。** 沒有編輯器時，官方 git 預設用 `whitespace`：

1. 多個 `-m` 之間空一行。
2. 去掉每行結尾的空白，只算空格、tab、CR、LF。VT、FF、不換行空格（U+00A0）和全形空格（U+3000）都保留。
3. 去掉開頭和結尾的空行，連續的空行合併成一行，最後以一個換行結束。
4. 行首的空白、行中間的 CR 和 `#` 開頭的行都保留。

**訊息用在哪裡。**

| 位置 | 內容 |
|---|---|
| commit 物件 | 清理後的訊息 |
| `COMMIT_EDITMSG` | 清理後的訊息。取得 `index.lock` 之後、寫入任何物件之前寫入；寫不進去就交給官方 git |
| 標準輸出的標題 | 第一段的各行，以一個空格相連 |
| reflog | 只有第一行，連續的空白合併成一個空格，開頭的空白去掉 |

**交給官方 git 的情況**（都在寫入任何檔案之前判斷）：

| 情況 | 官方 git 的行為 | 原因 |
|---|---|---|
| 清理後是空的，或每行都以 `Signed-off-by:` 開頭 | 停止，狀態 1。`Signed-off-by:` 後面沒有內容時仍會 commit，rush 不另外區分 | `arguments` |
| 訊息，或作者、提交者的名稱與信箱，含 U+FDD0–U+FDEF 或每個平面最後兩個字元（例如 U+FFFE） | 當成不是 UTF-8：轉換整個 commit 並印出警告 | 訊息是 `arguments`，其餘是 `state`。設定檔中的名稱也一樣 |
| `commit.cleanup` 不是 `default`、`whitespace` 或 `scissors`，或設定了不只一次 | `strip` 會刪除註解行，`verbatim` 不清理，其他值是錯誤。`scissors` 沒有編輯器時和 `whitespace` 相同 | `config-commit` |
| 有 `core.commentChar` 或 `core.commentString` | 有效的值不影響 `whitespace`；`auto` 會印出警告，空的值是錯誤 | `config-commit` |
| `i18n.commitEncoding` 或 `i18n.logOutputEncoding` 不是 `UTF-8`、`utf-8`、`UTF8` 或 `utf8`，或設定了不只一次 | 前者在 commit 物件加一行 `encoding`，後者轉換標準輸出的標題 | `config-commit` |
| 有 `SQUASH_MSG`、`MERGE_MSG`、`MERGE_MODE`、`MERGE_RR` 或 `AUTO_MERGE` | commit 後刪除其中的檔案（`MERGE_RR` 除外），以免下一次 commit 用到舊的訊息 | `state` |

不是 UTF-8 的參數在更早的地方就交給官方 git（[029](029-non-utf8-bytes.md)）。

### 啟用 `commit` 前還有的差異

2026-12-24 審查時和官方 git 比對得到，修改前就有。不含 #50 和 #51：

- 名稱與信箱前後的空白和部分標點（例如 `,`、`:`、`;`、`'`、`"`、`\`），以及其中的 `<`、`>` 和換行，沒有像官方 git 那樣去掉。已啟用的 `worktree add` 寫 reflog 時也會遇到；名稱含換行時，一筆紀錄會變成兩行。
- 作者和提交者不同時，標準輸出少一行 ` Author:`。
- 已有 `HEAD.lock`，或已暫存的物件不存在時，官方 git 停止，rush 仍會 commit。
- 無法更新 ref 或寫入物件時，寫入一部分之後才交給官方 git。
- 沒有處理 `core.sharedRepository` 的檔案權限；index 是空的時候多寫一個空的 tree 物件；啟用 `rerere` 時沒有建立空的 `MERGE_RR`。

### 測試

測試在 `src/git/write/commit_tests.rs`，因為命令停用時無法從命令列執行原生實作。

## 風險

- **hooks**：`pre-commit`、`commit-msg`、`pre-push`、`post-checkout`、`post-merge` 等使用者的 hooks 會執行外部程式。rush 不重新實作 hooks，遇到就交給 `git`。
- **簽章**：`commit.gpgsign` 會呼叫 gpg，可能跳出密碼提示。遇到就交給 `git`。
- **index 與 lock**：寫入要取得 `index.lock`；失敗或被 Ctrl-C 中斷時要釋放，並留下與 `git` 相同的狀態。
- **config**：`user.name`、`user.email`、`user.useConfigOnly`、`core.autocrlf`、`core.hooksPath`、`commit.template` 都會改變結果。
- **`checkout` 的歧義**：`git checkout X` 可能是分支，也可能是路徑。只接手無歧義的形式（例如 `git checkout -b`、明確的 `--`）；其餘交給 `git`。
- **`worktree add`**：會執行 checkout，包括 smudge filter（例如 LFS）。有 filter 時交給 `git`。
- **`fetch`、`push`**：需要 HTTPS（D4）與 credential helper。rush 不讀取或儲存 credential；使用 `git` 已設定的 credential helper，或交給 `git`。
- **改變公開資料**：`push` 會改變遠端。測試環境與正式的 repo 必須分開；正式 repo 的 push 只有在使用者決定後才能在 rush 內執行。
