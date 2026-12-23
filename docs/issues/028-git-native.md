# 028 git 完整原生支援

**版本 1.0 · 2026-12-23 · P0**　GitHub epic [#230](https://github.com/chrischeng-c4/rush/issues/230) · 本文件 [#231](https://github.com/chrischeng-c4/rush/issues/231) · [索引](README.md)

本文件是規格與設計。工作項目、順序、驗收條件和進度只記在 GitHub：[#230](https://github.com/chrischeng-c4/rush/issues/230) 與它的 sub-issue。

## 1. 決定

2026-12-23 維護者決定：以 Rust 完整重寫 git，分階段進行，目標是不必安裝官方 git。每個階段結束時由維護者決定是否繼續。

- 這取代 2026-12-21「修正確性、做到階段 2 就停、不全部重寫」的決定（[研究第 8 節](../research/native-git.md#8-已決定)）。
- 這是「不重寫整套 CLI」的例外，與 `gws`（[024](024-gws-native.md)）、`gh`／`glab`（[026](026-gh-glab-native.md)）相同。
- 理由是不必安裝官方 git，不是節省 CPU。研究估計全部原生的上限約每天 36 CPU 秒（中型 repo、30 天平均用量），而 merge、rebase 這類命令合計每天不到 1 CPU 秒。

## 2. 範圍

「完整」指對照版本的指令與參數，加上終端機輸出、互動形式和說明文字。提議的對照版本是 2.54.0，也就是目前 macOS 開發工具附的版本（[第 10 節](#10-等維護者決定)）。

平台是 macOS。Linux 繼續用官方 git。

`git --list-cmds` 在 2.54.0（Apple Git-157）列出下列 158 個指令：

| 類別（git 的分組） | 數量 | 例子 |
|---|---:|---|
| 主要命令 | 46 | `add`、`commit`、`merge`、`rebase`、`clone`、`push` |
| 輔助：修改 | 12 | `config`、`reflog`、`remote`、`repack` |
| 輔助：查詢 | 17 | `blame`、`fsck`、`merge-tree`、`rerere` |
| 底層：修改 | 20 | `apply`、`update-index`、`update-ref`、`index-pack` |
| 底層：查詢 | 24 | `cat-file`、`rev-list`、`merge-base`、`for-each-ref` |
| 同步 repo 與其輔助程式 | 11 | `fetch-pack`、`send-pack`、`upload-pack`、`receive-pack` |
| 內部輔助 | 18 | `check-ignore`、`credential`、`interpret-trailers` |
| 其他版本控制系統與郵件 | 10 | `svn`、`p4`、`send-email`、`request-pull` |

正式的指令和參數清單由 [#232](https://github.com/chrischeng-c4/rush/issues/232) 的覆蓋表產生。

**不重寫的外部程式。** git 自己會啟動的程式仍由 rush 啟動：`ssh`、`gpg`、編輯器、分頁程式、hooks、filter（含 Git LFS）、使用者設定的 credential helper、mergetool。隨 git 附帶的 `git-credential-osxkeychain` 會跟著官方 git 一起消失，所以由 rush 提供。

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

rush 讀寫官方格式的物件、pack、index、refs、reflog 和設定，不另外建立自己的資料。所以可以混用 rush、官方 git 和 IDE，也可以隨時改回官方 git。遇到不認得的格式或必要的 extension 時不寫入。

### 4.3 交給官方 git 的規則

移除官方 git 之前，還沒支援的形式交給它：

1. 判斷在改動任何東西之前完成。寫入開始後，失敗就回報，不重跑，也不改交官方 git。
2. 每個命令各自切換。沒通過[第 7 節](#7-驗證)測試的命令維持官方 git。
3. 交出去的原因記在本機，不含引數與路徑（[#196](https://github.com/chrischeng-c4/rush/issues/196)）。
4. 找不到官方 git 時，不支援的形式要明確回報是哪個形式不支援，不能當作成功。

大 repo 交給官方 git 的門檻（[#200](https://github.com/chrischeng-c4/rush/issues/200)）是過渡做法。最後沒有官方 git 可用，所以階段 2 要讓 `status`、`diff`、`grep` 平行掃描，再移除門檻。

### 4.4 其他程式呼叫的 `git`

編輯器、cargo、hooks 和 script 不經過 rush 的 shell，而是依 `PATH` 執行 `git`。所以階段 4 要提供名稱為 `git` 的進入點，由同一個 rush 執行檔處理。

- 進入點要符合直接執行 git 的行為：參數不經過 shell 解析，支援 `GIT_*` 環境變數、`git --exec-path`，以及 `PATH` 上的 `git-<名稱>` 外部子命令。
- 在移除官方 git 之前，rush 尋找官方 git 時必須跳過自己的進入點，避免無限呼叫自己。
- 不修改 `/usr/bin/git`。安裝位置和開關到階段 4 再設計。

### 4.5 成本

沒有用到 git 的命令不能變慢，也不能在啟動時讀取 git 設定。互動元件只在終端機使用，agent 路徑不載入。

## 5. 寫入安全

- **順序：** 先寫物件，再更新 index 與工作目錄，最後更新 ref。中斷後，舊的 ref 仍指向完整的內容。
- **覆寫前檢查：** 覆寫或刪除工作目錄的檔案前，確認沒有未提交的修改，檢查要包含 ctime 與 racy 的情況（[#189](https://github.com/chrischeng-c4/rush/issues/189)）。
- **鎖定檔：** 使用官方的 `.lock` 檔名與規則。收到 `SIGINT`、`SIGTERM`、`SIGHUP` 時清掉自己的鎖定檔（[#197](https://github.com/chrischeng-c4/rush/issues/197)）。
- **多個 ref：** 官方 git 保證全部成功或全部不動的操作，rush 也要做到。
- **gc 與 prune：** 刪除物件前，要考慮其他行程正在寫入、reflog、其他 worktree 與 index 的引用。這是最後才啟用的命令之一。
- **guard：** 執行前的檢查不變，每個新的原生命令都要補上對應的測試。guard 的判斷不變鬆。

## 6. 授權

官方 git 是 GPL-2.0-only，rush 是 MIT。[#195](https://github.com/chrischeng-c4/rush/issues/195) 已檢查過當時的程式。之後的實作：

- 依據公開的格式與協定文件、說明文件，以及黑箱測試。
- 不抄錄、不翻譯官方程式碼。寫實作的 session 不讀官方的 C 原始碼。
- 說明文字與錯誤訊息要和官方相同時，先確認能否使用，再決定做法。`--help` 顯示的 man page 是 GPL 文件，不能直接放進 rush。
- 官方測試套件只在本機執行，不放進 repo。

## 7. 驗證

每個命令改成原生之前，要通過：

| 測試 | 內容 |
|---|---|
| 與官方 git 對照 | 同一個一次性 repo 的兩份副本各跑一次，比對輸出、結束狀態、refs、index、reflog、工作目錄與 hooks 的執行紀錄 |
| 官方測試套件 | 該命令對應的 `t/` 腳本。通過數要排除實際交給官方 git 的部分（[#232](https://github.com/chrischeng-c4/rush/issues/232)） |
| 中斷 | 在每個寫入步驟中斷，之後 `git fsck` 通過，未提交的修改仍在 |
| 交接 | rush 停在衝突時，官方 git 能 `--continue` 或 `--abort`；反過來也可以 |
| 併發 | 多個 rush 與官方 git 同時操作同一個 repo |
| 效能 | release 版，小、中、大 repo，分開記錄 CPU 與經過時間 |

不在使用者的 repo 上為了比對而重跑寫入。網路測試只用本機伺服器。

## 8. 階段

| 階段 | 範圍 | 進入下一階段的條件 |
|---|---|---|
| 0 | 規格、覆蓋表、官方測試套件的執行工具 | 能分辨哪些測試真的由 rush 通過 |
| 1 | 修好現有命令（[#193](https://github.com/chrischeng-c4/rush/issues/193)，即研究文件的階段 0–2） | 五個暫停的命令恢復原生，中斷測試通過；常見設定下仍使用原生 |
| 2 | 本機日常命令、hooks、filter、簽章、終端機與互動形式、平行掃描 | 對應的官方測試通過；大 repo 的經過時間不比官方 git 長 |
| 3 | `merge`、`rebase`、`cherry-pick`、`revert`、`stash`、`apply`、`am`、`rerere` | 對應的官方測試與交接測試通過 |
| 4 | 寫 pack、網路傳輸、登入、維護、submodule、partial clone、SHA-256、reftable、其餘指令、`git` 進入點 | 在沒有官方 git 的機器上驗收 |

階段 3、4 的 sub-issue 在進入前才拆，因為做法取決於前面的結果。

## 9. 工作量與風險

研究估計，目前沒有原生實作的主要部分是 4–9 萬行 Rust，不含測試（由官方 C 程式的行數推算，換算率沒有實測，見[方案 C](../research/native-git.md#方案-c全部重寫資料結構不變保留-apfs-worktree)）。

| 風險 | 處理 |
|---|---|
| 寫入錯誤造成資料遺失 | 第 5 節的規則；沒通過中斷測試就不啟用 |
| 官方 git 持續更新 | 固定對照版本；換版本另開 issue，用覆蓋表找出差異 |
| 做到一半停下 | 每個命令各自切換，任何時候停下，已完成的部分都能使用 |
| 執行檔變大、啟動變慢 | 每個階段結束時量測執行檔大小與 `rush -c true` |

## 10. 等維護者決定

| # | 事項 | 提議 |
|---|---|---|
| 1 | 對照版本 | 固定為 2.54.0 |
| 2 | 圖形介面（`gui`、`gitk`、`citool`、`gitweb`、`instaweb`）與其他版本控制系統的橋接（`svn`、`p4`、`cvs*`、`archimport`） | 排除，回報不支援。它們是另外的 Tcl、Perl、Python 程式，不是 git 的核心 |
| 3 | 寫入命令通過測試後是否直接啟用 | 維持[路線圖](../roadmap.md#4-每個內建命令與回退的規則)規則 11，每個寫入命令都由維護者同意後才啟用 |
