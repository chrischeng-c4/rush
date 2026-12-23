# 028 git 完整原生支援

**版本 1.0 · 2026-12-23 · P0**　GitHub epic [#230](https://github.com/chrischeng-c4/rush/issues/230) · 本文件 [#231](https://github.com/chrischeng-c4/rush/issues/231) · [索引](README.md)

本文件是規格與設計。工作項目、順序、驗收條件和進度只記在 GitHub：[#230](https://github.com/chrischeng-c4/rush/issues/230) 與它的 sub-issue。

## 1. 決定

2026-12-23 維護者決定：以 Rust 完整重寫 git，分階段進行，目標是不必安裝官方 git。每個階段結束時由維護者決定是否繼續。

- 這取代 2026-12-21「修正確性、做到階段 2 就停、不全部重寫」的決定（[研究第 8 節](../research/native-git.md#8-已決定)）。
- 這是「不重寫整套 CLI」的例外，與 `gws`（[024](024-gws-native.md)）、`gh`／`glab`（[026](026-gh-glab-native.md)）相同。
- 對照版本固定為 2.54.0，換版本另開 issue。
- 不含圖形介面（`gui`、`gitk`、`citool`、`gitweb`、`instaweb`）和其他版本控制系統的橋接（`svn`、`p4`、`cvs*`、`archimport`）。移除官方 git 後，這些指令回報不支援。
- 每個寫入命令通過測試後，附上結果，由維護者同意才啟用（[路線圖](../roadmap.md#4-每個內建命令與回退的規則)規則 11）。
- 理由是不必安裝官方 git，不是節省 CPU。研究估計全部原生的上限約每天 36 CPU 秒（中型 repo、30 天平均用量），而 merge、rebase 這類命令合計每天不到 1 CPU 秒。

## 2. 範圍

「完整」指對照版本的指令與參數，加上終端機輸出、互動形式和說明文字。平台是 macOS，Linux 繼續用官方 git。這一段和下方不重寫的外部程式是提議，合併本文件時一併確認。

**指令清單。** 2.54.0（Apple Git-157）用 `git --list-cmds=list-<類別>` 列出的九個類別，合計 158 個：

| 類別（git 的分組） | 數量 | 例子 |
|---|---:|---|
| 主要命令 | 46 | `add`、`commit`、`merge`、`rebase`、`clone`、`push` |
| 輔助：修改 | 12 | `config`、`reflog`、`remote`、`repack` |
| 輔助：查詢 | 17 | `blame`、`fsck`、`merge-tree`、`rerere` |
| 底層：修改 | 20 | `apply`、`update-index`、`update-ref`、`index-pack` |
| 底層：查詢 | 24 | `cat-file`、`rev-list`、`merge-base`、`for-each-ref` |
| 同步 repo 與其輔助程式（兩類） | 11 | `fetch-pack`、`send-pack`、`upload-pack`、`receive-pack` |
| 內部輔助 | 18 | `check-ignore`、`credential`、`interpret-trailers` |
| 其他版本控制系統與郵件 | 10 | `svn`、`p4`、`send-email`、`request-pull` |

`git --list-cmds=main` 列出 174 個實際的程式，和上表不完全相同：有 29 個不在上表。其中使用者會直接用到的別名與指令（`init-db`、`stage`、`fsck-objects`、`pickaxe`、`subtree`）要支援。其餘是官方 git 內部使用的程式（例如 `remote-https`、`submodule--helper`、`checkout--worker`、`merge-*` 策略），rush 提供相同的功能，不一定提供同名的程式；是否有其他程式直接呼叫它們，由 [#232](https://github.com/chrischeng-c4/rush/issues/232) 逐一確認。覆蓋表以兩份清單的聯集為準，每一項都要標明處理方式。

**不重寫的外部程式。** git 自己會啟動的程式仍由 rush 啟動：`ssh`、`gpg`、編輯器、分頁程式、hooks、filter（含 Git LFS）、使用者設定的 credential helper、mergetool。

**隨官方 git 一起消失的東西。** `git-credential-osxkeychain` 和 Apple 內附的系統設定（其中設定了 `credential.helper=osxkeychain`）都屬於官方 git。rush 要同時提供這個 helper 和預設值，否則 HTTPS 登入會失效。

## 3. 現況

`src/git/` 共約 1.3 萬行（含單元測試），直接讀寫官方的檔案格式。

- 16 個命令有部分形式的原生實作：`rev-parse`、`ls-files`、`ls-tree`、`branch`、`status`、`show`、`diff`、`log`、`grep`、`add`、`commit`、`switch`、`checkout`、`worktree`、`fetch`、`push`。
- 其中 `commit`、`switch`、`checkout`、`fetch` 和 `worktree remove` 因為已知問題，暫時全部交給官方 git（[015](015-git-writes-and-network.md#暫時交給官方-git194)）。
- `fetch`、`push` 只支援本機路徑和 `file://`。
- stdout 是終端機時不使用原生實作（`worktree add` 除外）。
- 很多常見設定會讓命令改用官方 git，清單見[研究 1.2 節](../research/native-git.md#12-整批回退的條件)。

## 4. 架構

### 4.1 在 rush 行程內執行

git 的工作在當次的 rush 行程內完成，不經過 daemon。工作目錄、環境變數、輸入輸出和 Ctrl-C 都屬於那一次命令，而 repo 就在本機，沒有連線可以共用。研究也估計，由 daemon 快取 index 省不了多少時間。階段 4 的 HTTPS 是否共用 daemon 的連線，到時依量測決定；SSH 一律啟動 `ssh`。

### 4.2 檔案格式不變

rush 讀寫官方格式的物件、pack、index、refs、reflog 和設定，不另外建立自己的資料。所以可以混用 rush、官方 git 和 IDE，也可以隨時改回官方 git。`worktree add` 保留現有的 APFS clone。

遇到不認得的格式或必要的 extension 時，不讀也不寫。用錯誤的方式讀取會得到錯誤的答案，例如把 reftable 的 repo 當成沒有分支。

### 4.3 交給官方 git 的規則

移除官方 git 之前，還沒支援的形式交給它：

1. 判斷在產生任何效果之前完成。效果包括改動檔案、啟動 hook、filter、編輯器或 credential helper，以及送出網路請求。之後失敗就回報，不重跑，也不改交官方 git。
2. 每個命令各自切換。沒通過[第 7 節](#7-驗證)測試的命令維持官方 git。
3. 交出去的原因記在本機，不含引數與路徑（[#196](https://github.com/chrischeng-c4/rush/issues/196)）。

**沒有官方 git 時。**

- 不能只看路徑是否存在。macOS 的 `/usr/bin/git` 是 Apple 的轉接程式，沒有開發工具時檔案仍在，但無法執行 git。錯誤訊息會隨情況不同，不可依賴訊息內容判斷。以無效的開發工具路徑模擬時，它回傳 1；真正沒有安裝的機器尚未測試。判斷時也不可觸發安裝開發工具的視窗。
- 不支援的形式要指出是哪個形式，並回傳 128（git 本身的嚴重錯誤）。不可回傳 0 或 1，因為 `diff --quiet`、`merge-base --is-ancestor`、`config --get` 等命令用 1 表示正常的答案。
- 已支援的形式不可依賴官方 git。目前 `git_usable`（`src/shell.rs`）只在 `git` 位於三個固定路徑時才使用原生實作，要改掉。使用者自己放在 `PATH` 前面的 `git` 包裝程式仍要照常執行。

大 repo 交給官方 git 的門檻（[#200](https://github.com/chrischeng-c4/rush/issues/200)）和開了 fsmonitor 時的規則（[#201](https://github.com/chrischeng-c4/rush/issues/201)）是過渡做法。階段 2 要讓 `status`、`diff`、`grep` 平行掃描，再移除門檻。fsmonitor 只用來加速：沒有它時，完整掃描工作目錄也會得到正確結果。是否提供 `fsmonitor--daemon` 在階段 4 依量測決定。

### 4.4 其他程式呼叫的 `git`

編輯器、cargo、hooks 和 script 不經過 rush 的 shell，而是依 `PATH` 執行 `git`。所以階段 4 要提供名稱為 `git` 的進入點，由同一個 rush 執行檔處理。

- 進入點是否套用 guard，在階段 4 由維護者決定。其他程式和使用者的 script 也會經過這裡。
- 進入點要符合直接執行 git 的行為：參數不經過 shell 解析，支援 `GIT_*` 環境變數、`git --exec-path`，以及 `PATH` 上的 `git-<名稱>` 外部子命令。
- 在移除官方 git 之前，rush 尋找官方 git 時必須跳過自己的進入點，避免無限呼叫自己。
- 不修改 `/usr/bin/git`。安裝位置和開關到階段 4 再設計。

### 4.5 成本

沒有用到 git 的命令不能變慢，也不能在啟動時讀取 git 設定。互動元件只在終端機使用，agent 路徑不載入。

在互動式 shell 裡，git 要在獨立的前景程序群組執行（由 rush fork），保留 Ctrl-C 和 Ctrl-Z（路線圖規則 7）。4.1 節的「行程內」指 agent 路徑。

## 5. 寫入安全

### 5.1 不遺失內容

- **基本原則：** 覆寫或刪除任何內容之前，它必須已經能從 ref、reflog 或狀態檔找回來，或已確認和已提交的內容相同。例外是被忽略的檔案：依官方行為處理，`switch` 會以分支中的版本取代它，`worktree remove` 會一起刪除（2026-12-23 以 2.54.0 確認）。
- **順序依命令而定，不能通用：**
  - `commit`：先寫物件，最後更新 ref。
  - `commit -a` 和 `commit -- <路徑>`：新的 index 先寫在 `index.lock`，更新 ref 之後才取代原本的 index。hook 或 ref 更新失敗時，原本的 index 不變。官方 2.54.0 也是這個順序。
  - `switch`：先寫物件並檢查全部路徑，再更新工作目錄與 index，最後更新 `HEAD`。
  - `stash` 和 `--autostash`：先寫物件和 `refs/stash`（或 autostash 的狀態檔），之後才還原工作目錄。順序相反時，中斷會讓使用者的修改只剩下找不到的物件。官方 2.54.0 也是這個順序（2026-12-23 用 `reference-transaction` hook 確認）。
  - 使用者明確要求捨棄的形式（例如 `restore`、`reset --hard`）依官方行為執行，由 guard 把關。
- **覆寫前檢查：** 在寫入第一個檔案前檢查全部路徑，涵蓋未提交的修改和**未追蹤且沒有被忽略的檔案**（[#48](https://github.com/chrischeng-c4/rush/issues/48)）。檢查包含 ctime 與 racy 的情況（[#189](https://github.com/chrischeng-c4/rush/issues/189)）。symlink 與既有路徑的規則沿用 [015](015-git-writes-and-network.md)。
- **多個 ref：** 官方 git 保證全部成功或全部不動的操作，rush 也要做到。
- **鎖定檔：** 使用官方的 `.lock` 檔名與規則。收到 `SIGINT`、`SIGTERM`、`SIGHUP` 時清掉自己的鎖定檔（[#197](https://github.com/chrischeng-c4/rush/issues/197)）。
- **寫入磁碟：** 遵守 `core.fsync` 及其預設值。預設同步 pack，不同步 loose object（包括剛建立的 commit）。

### 5.2 gc、prune 與 repack

這些命令會永久刪除物件，所以最後才啟用：

- 保留所有可從 ref、reflog、每個 worktree 的 index 與 `HEAD`、進行中的狀態（`MERGE_HEAD`、rebase、autostash）找到的物件。
- 遵守寬限期（`gc.pruneExpire` 預設兩週），避免刪掉其他行程正在寫入的物件。
- 不動有 `.keep` 的 pack。promisor pack 不和其他 pack 混合，重新打包後保留 `.promisor` 標記。`alternates` 讓其他 repo 借用本 repo 的物件，而本 repo 無從得知是誰，所以維持官方的行為與警告。
- 新的 pack 寫完、驗證並同步到磁碟後，才刪除舊的物件。
- **自動維護：** 官方的 `commit`、`fetch` 等命令結束時會執行 `git maintenance run --auto`，rush 目前沒有。恢復原生的 `commit` 和 `fetch` 時要保留這個行為：官方 git 存在時由它執行，移除前改為原生。

### 5.3 不信任的 repo

repo 的設定和 hooks 可以指定要執行的程式。官方 git 用 `safe.directory` 拒絕其他使用者擁有的 repo，並可用 `safe.bareRepository` 限制 bare repo（預設不限制）。`src/git/` 目前沒有這些檢查。rush 自己執行 hooks、filter 或設定中的任何程式之前，必須先有相同的檢查和測試。`safe.*` 只能從系統設定、使用者的全域設定和命令列讀取，**不可採用 repo 自己的設定**，否則惡意的 repo 可以宣告自己安全；這一點要有測試。

### 5.4 guard

目前 guard 只檢查 `reset`、`clean`、`push`、`branch`、`checkout`、`switch`、`worktree` 的危險形式。新命令改成原生前，要逐一決定其他會遺失內容的形式是否也要擋，例如 `restore`、`stash drop`、`stash clear`、`rm -f`、`reflog expire`、`gc --prune=now`、`update-ref -d`。現有的判斷不變鬆。

## 6. 授權

官方 git 是 GPL-2.0-only，rush 是 MIT。[#195](https://github.com/chrischeng-c4/rush/issues/195) 已檢查過當時的程式。之後的實作：

- 依據公開的格式與協定文件、說明文件，以及黑箱測試。
- 不抄錄、不翻譯官方的任何程式碼。寫實作的 session 不讀官方原始碼，包括 C、shell 和 Perl 程式（`git --exec-path` 裡就有可直接閱讀的 script，例如 `mergetool`、`request-pull`）、測試腳本、範本與翻譯。
- 官方測試套件只在本機執行，不放進 repo。測試失敗時，由另一個不寫實作的 session 閱讀腳本，只用文字描述預期行為，再交給寫實作的 session。
- man page 和 `git init` 複製的範例 hooks 也是官方 git 的內容，不能直接放進 rush。說明文字與錯誤訊息要和官方相同時，先確認能否使用，再決定做法。

## 7. 驗證

每個命令改成原生之前，要通過：

| 測試 | 內容 |
|---|---|
| 與官方 git 對照 | 同一個一次性 repo 的兩份副本各跑一次，比對輸出、結束狀態、refs、index、reflog、工作目錄與 hooks 的執行紀錄 |
| 官方測試套件 | 該命令對應的 `t/` 腳本。**受測命令**的每次呼叫都要由 rush 執行；測試用來準備 repo 的其他命令（例如 `init`、`update-index`）可以使用官方 git，另外列出（[#232](https://github.com/chrischeng-c4/rush/issues/232)） |
| 中斷 | 在每個寫入步驟中斷，之後 `git fsck` 通過，未提交的修改和未追蹤且沒有被忽略的檔案仍在或找得回來 |
| 維護命令 | `gc` 等命令前後，5.2 節列出的可達物件完全相同，寬限期內的物件仍在；同時有其他行程寫入時也一樣 |
| 交接 | rush 停在衝突時，官方 git 能 `--continue` 或 `--abort`；反過來也可以 |
| 併發 | 多個 rush 與官方 git 同時操作同一個 repo |
| 效能 | release 版，小、中、大 repo，分開記錄 CPU 與經過時間 |

**對照的官方 git 必須是 2.54.0。** 測試目前使用 `/usr/bin/git`，版本由開發工具決定，CI 與本機可能不同（[#34](https://github.com/chrischeng-c4/rush/issues/34)）。[#232](https://github.com/chrischeng-c4/rush/issues/232) 要讓比對測試確認版本，不符時明確回報，不可直接當作通過。

不在使用者的 repo 上為了比對而重跑寫入。網路測試只用本機伺服器。

### 7.1 覆蓋表

資料在 [`tests/git_suite/`](../../tests/git_suite/)：

| 檔案 | 內容 | 怎麼產生 |
|---|---|---|
| `inventory.tsv` | 2.54.0 的指令、子指令與參數名稱，以及參數是否取值 | 產生器，不手改 |
| `scope.tsv` | 每個指令的處理方式：要支援、排除，或官方內部程式 | 手寫 |
| `claims.tsv` | rush 目前處理的指令與參數，各附一個實際可執行的例子 | 手寫，由測試驗證 |

- 清單取 `git --list-cmds` 九個 `list-*` 類別與 `main` 的聯集（187 個）。參數名稱取自官方 git 的 `-h`、`--git-completion-helper-all`，以及說明文件的語法摘要和標題。測試用 `git_suite prepare` 建置的 2.54.0 重新產生清單並比對；改用系統的 2.54.0 時沒有說明文件，只比對指令名稱。只保存名稱，不保存說明文字。
- 沒有列在 `claims.tsv` 的項目就是交給官方 git。目前終端機輸出仍交給官方 git，所以 rush 處理的項目都算「部分」，沒有「原生」。
- 測試以 `RUSH_TOOL_STRICT=1` 執行每個例子：rush 必須自己處理，而且 stdout、stderr 和結束狀態和官方 git 相同；會寫入的命令另外比對 index、refs、worktree、設定、檔案和 `git fsck`。測試也反向逐一試 16 個命令的其他參數，rush 自己處理而沒有列出時失敗。反向檢查每次只加一個參數和一組固定的值，所以只在其他組合才由 rush 處理的參數可能漏列。
- 對照的官方 git 必須是 2.54.0，來自 `git_suite prepare` 或系統；沒有時測試失敗。CI 會建置並快取這個版本。
- 結果與官方 git 不同但仍由 rush 處理的例子，要在 `claims.tsv` 標明對應的 issue。

```sh
cargo run --example git_coverage                      # 印出覆蓋狀態與總數
cargo run --example git_coverage -- generate <原始碼>   # 重新產生清單，版本不是 2.54.0 就停止
```

### 7.2 官方測試套件

```sh
cargo run --example git_suite -- prepare       # 下載、核對雜湊並建置 2.54.0，放在快取目錄
cargo run --example git_suite -- run status    # 一個命令對應的全部腳本
cargo run --example git_suite -- run t7508     # 指定的腳本
```

**怎麼確認是 rush 通過。** 每一次 git 呼叫都有紀錄，分成三種：

| 紀錄 | 來源 | 由誰執行 |
|---|---|---|
| `call` | 測試腳本呼叫的 `git` | rush（`rush -c 'git "$@"'`） |
| `official` | rush 不處理、交出來的呼叫 | 官方 git |
| `inner` | 官方 git 的執行目錄裡的 `git` 與所有能執行的 `git-*`，也就是 hook、git 的 script 和官方 git 自己的呼叫 | 官方 git |

一個腳本要同時符合下列條件，才算由 rush 通過（`by_rush`）：

- 官方 git 通過的項目，rush 也都通過，而且至少有一項通過。只有 rush 那次才出現的項目不能忽略。
- 受測命令至少呼叫一次，而且沒有任何一次是 `official` 或 `inner`。`official` 或 `inner` 的名稱不在指令清單時，可能是展開後會執行受測命令的 alias，也視為受測命令。
- 腳本有跑完。無法寫入紀錄時，那次呼叫直接失敗。

官方 git 內部使用受測命令和 hook 使用它無法分開，所以都擋下，寧可少算。準備測試用的其他命令另外列出。

**對照組。** `run --control` 用 `/bin/sh` 代替 rush，其他都相同。這時的失敗來自工具，不是 rush。判斷 rush 的失敗之前，先用它確認同一個腳本沒有問題。

**官方 git 的結果。** 每個腳本先只用官方 git 跑一次並存起來，腳本內容或版本改變就重跑。官方 git 也失敗的項目不算 rush 的問題；有失敗時會重試一次，而且不存。

**限制：**

- 測試框架會設定很多 `GIT_*` 變數，rush 看到不認得的 `GIT_*` 就全部交給官方 git。包裝程式先收起框架固定設定的變數（逐一列名），交給官方 git 時再還原。測試本身設定的變數（例如 `GIT_DIR`）不收起。
- rush 只對固定位置的 `git` 使用原生實作。debug 版可用 `RUSH_TEST_STANDARD_DIR` 把測試目錄也當成固定位置，release 版沒有這個開關。
- 每一次「啟動 git 程式」才有紀錄。官方 git 直接在自己的行程內執行其他功能時沒有紀錄，例如 `git pull` 內部的合併。
- rush 不看 `GIT_CEILING_DIRECTORIES`，所以工作目錄的上層有 `.git` 時拒絕執行，避免寫到外層的 repo。可用 `RUSH_GIT_SUITE_DIR` 換位置。
- 測試套件與原始碼只放在快取目錄，不放進 repo；CI 只建置對照用的 git，不執行這個套件。測試的 `HOME` 是暫存目錄，不會讀寫使用者的 `~/.gitconfig`。

### 7.3 起點（2026-12-23）

debug 版、`ad559d3`，`git_suite run all`。之後每個階段用同一個方式比較。

- **由 rush 通過的腳本：230 個中有 4 個**（`t2404`、`t3006`、`t4024`、`t4044`）。
- 6,639 個項目：通過 6,278，rush 造成的失敗 76，跳過 239，官方 git 在這台電腦也失敗或已知會失敗 46。通過的項目大多是官方 git 執行的，不能當成 rush 的進度。
- 受測命令呼叫 7,361 次，其中 6,818 次（93%）交給官方 git。測試常用少見的參數和設定，這個比例不代表日常使用。

| 命令 | 腳本 | 由 rush 通過 | 通過的項目 | 失敗的項目 | 呼叫 | 由 rush 執行 |
|---|---:|---:|---:|---:|---:|---:|
| `rev-parse` | 12 | 0 | 307 | 2 | 476 | 30% |
| `ls-files` | 13 | 1 | 109 | 0 | 100 | 10% |
| `ls-tree` | 6 | 0 | 120 | 5 | 138 | 28% |
| `branch` | 6 | 0 | 247 | 16 | 386 | 5% |
| `status` | 12 | 0 | 348 | 1 | 344 | 3% |
| `show` | 2 | 0 | 246 | 2 | 88 | 1% |
| `diff` | 61 | 2 | 1,664 | 11 | 1,219 | 4% |
| `log` | 14 | 0 | 627 | 7 | 1,145 | 2% |
| `grep` | 7 | 0 | 329 | 4 | 354 | 8% |
| `add` | 12 | 0 | 332 | 2 | 377 | 26% |
| `commit` | 15 | 0 | 409 | 18 | 507 | 0% |
| `switch` | 2 | 0 | 20 | 0 | 41 | 0% |
| `checkout` | 29 | 0 | 308 | 0 | 459 | 0% |
| `worktree` | 7 | 1 | 344 | 9 | 743 | 15% |
| `fetch` | 22 | 0 | 938 | 1 | 845 | 0% |
| `push` | 19 | 0 | 333 | 1 | 564 | 2% |

同一個腳本可以測兩個命令，所以各列相加會大於總數。跳過的項目多半缺少選用的程式或函式庫（例如 GPG、PCRE）。

## 8. 階段

| 階段 | 範圍 | 進入下一階段的條件 |
|---|---|---|
| 0 | 規格、覆蓋表、官方測試套件的執行工具 | 能分辨哪些測試真的由 rush 通過 |
| 1 | 修好現有命令（[#193](https://github.com/chrischeng-c4/rush/issues/193)，即研究文件的階段 0–2） | 五個暫停的命令恢復原生並通過中斷測試；[#199](https://github.com/chrischeng-c4/rush/issues/199) 列出的每種形式，在設定不影響結果時都由原生執行 |
| 2 | 本機日常命令、`init`、`safe.directory`、hooks、filter、簽章、終端機與互動形式、平行掃描 | 每個命令對應的官方測試通過；6 萬檔的 repo，`status`、`diff`、`grep` 的經過時間不比官方 git（預設設定）長 |
| 3 | `merge`、`rebase`、`cherry-pick`、`revert`、`stash`、`apply`、`am`、`rerere` | 對應的官方測試與交接測試通過 |
| 4 | 寫 pack、網路傳輸、登入、維護、submodule、partial clone、SHA-256、reftable、其餘指令、`git` 進入點 | 在沒有 Xcode、開發工具和 Homebrew git 的 Mac 上驗收 |

[#202](https://github.com/chrischeng-c4/rush/issues/202)（上線 30 天後複查）不擋階段 2：是否繼續由維護者決定，不再由每天省下的 CPU 秒數決定。

階段 3、4 的 sub-issue 在進入前才拆，因為做法取決於前面的結果。

## 9. 工作量與風險

研究估計，四組主要的缺口（改寫歷史、傳輸、pack 維護、checkout 與 hooks）約 4–9 萬行 Rust，不含測試（由官方 C 程式的行數推算，換算率沒有實測，見[方案 C](../research/native-git.md#方案-c全部重寫資料結構不變保留-apfs-worktree)）。這不包含 reftable、SHA-256、`blame`、`bisect`、`fast-import`、說明文字等，所以本文件的完整範圍更大，目前沒有估計。

| 風險 | 處理 |
|---|---|
| 寫入錯誤造成資料遺失 | 第 5 節的規則；沒通過中斷測試就不啟用 |
| 官方 git 持續更新 | 固定對照版本；換版本另開 issue，用覆蓋表找出差異 |
| 做到一半停下 | 每個命令各自切換，任何時候停下，已完成的部分都能使用 |
| 執行檔變大、啟動變慢 | 每個階段結束時量測執行檔大小與 `rush -c true` |
