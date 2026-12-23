# 用 Rust 重寫 git：值不值得

研究日期 2026-12-20 至 21（12-21 依獨立審查修訂，同日寫入維護者的決定），議題 [#165](https://github.com/chrischeng-c4/rush/issues/165)。只做研究與量測，沒有改 `src/`、`tests/` 或相依套件。標為「推測」或「估計」的內容沒有實測。

> **方向已改變（2026-12-23）：** 維護者決定完整重寫、分階段進行，目標是不必安裝官方 git，見 [028](../issues/028-git-native.md) 與 epic [#230](https://github.com/chrischeng-c4/rush/issues/230)。以下保留 2026-12-21 的決定與理由作為紀錄；量測數據仍然有效。本文件的階段 0–2（epic [#193](https://github.com/chrischeng-c4/rush/issues/193)）是 028 的階段 1。

## 結論與決定

**決定（2026-12-21）：先修正確性（含資料遺失錯誤 [#189](https://github.com/chrischeng-c4/rush/issues/189)），做到常見設定下也能用（階段 2），然後停。遙測顯示每天還能省超過 100 CPU 秒才決定是否擴充。不整個重寫。工作排在 epic [#193](https://github.com/chrischeng-c4/rush/issues/193)。**

1. **原生寫入目前可能遺失未提交的修改。** 乾淨檢查沒有比較 ctime，也沒有 racy 檢查。在一次性 repo 重現：原生 `switch` 蓋掉未提交的修改，原生 `worktree remove` 把含修改的整個 worktree 刪掉；官方 git 兩者都看得到修改。修好前，寫入命令暫時交給官方 git（第 8 節決定 2）。
2. **rush 已經有約 1 萬行原生 git（`src/git/` 共約 1.2 萬行，含單元測試），但多數時候沒有生效。** 把 agent 實際用過的形式重播：最乾淨的設定下 63% 在行程內執行；加上 Git LFS 與幾個常見偏好後剩 17%；全域設定有 `include`／`includeIf` 時是 **0%**。0% 是量測這台機器的設定造成的，不代表每位使用者。
3. **小 repo 每次讀取省的 CPU 很少。** 和「rush 轉呼叫官方 git」比約省 6–8 ms；和「agent 直接執行官方 git」比只省約 3–5 ms。
4. **每天的總量也小。** 最近 30 天平均每個有紀錄的日子 1,874 次 git 呼叫。中 repo、全部原生的上限約 **每天 36 CPU 秒**（最近 7 天的量 3,328 次則約 65 秒），其中現有實作能在常見設定下多拿回的約 10 秒。
5. **大 repo 上原生實作目前比官方 git 慢（以等待時間算）。** 6 萬檔的 `status`：rush 562 ms，官方 git 158 ms，開 fsmonitor 後 35 ms。rush 是單執行緒，官方 git 會平行掃描。
6. **整個重寫幾乎買不到更多速度。** 長尾命令（`merge`、`rebase`、`apply`、`stash`、`cherry-pick`）約占呼叫的 2%，每天不到 1 CPU 秒。行數與取捨見第 6 節。

| 方案 | 結果 |
|---|---|
| **A. 擴充現有 `src/git/`** | **採用，做到階段 2** |
| B. 改用 gitoxide（gix） | 不引入；之後可以只評估 `gix-config` |
| C. 整個自行重寫 | 不做 |
| D. 常駐 daemon 快取 index 與物件 | 不採用。沒有檔案監看時省得很少 |
| E. 保留官方 git，只改呼叫方式與設定 | 部分採用：大 repo 的最大收益來自設定 |

## 1. 現況

### 1.1 什麼時候原生執行

agent 路徑（非互動、stdout 不是 TTY；`worktree add` 例外），且 `git` 解析到 `/usr/bin/git`、`/opt/homebrew/bin/git` 或 `/usr/local/bin/git`。其餘一律由原生回退到官方 git。已接手的形式清單見 [014](../issues/014-git-read-commands.md) 與 [015](../issues/015-git-writes-and-network.md)。

| 命令 | 原生接手的主要形式 |
|---|---|
| `rev-parse`、`ls-files`、`ls-tree`、`branch`（唯讀） | 常用旗標 |
| `status` | 只有 `--short`／`--porcelain`／`-sb`／`-u*`；不含無旗標的長格式 |
| `show`、`diff`、`log`、`grep` | 常用旗標；`diff` 遇 binary、rename、CRLF 回退 |
| `add` | 明確的檔案路徑（沒有 `-A`、`-u`） |
| `commit` | `-m`、`-q`、`-n`、`--allow-empty`（不含合併寫法 `-qm`、`-am`、`-F`） |
| `switch`、`checkout` | `switch <branch>`、`switch -c`、`checkout -b`，工作目錄須乾淨 |
| `worktree` | `list`、`add`、`remove`（無 `--force`） |
| `fetch`、`push` | **只有本機路徑或 `file://` 的 remote**。SSH、HTTPS 一律交給官方 git |

### 1.2 整批回退的條件

| 條件 | 影響範圍 | 原因 |
|---|---|---|
| 設定有 `include`、`includeIf` | 全部命令 | 不展開引入的檔案 |
| `core.fsmonitor`、`diff.external`、`log.showSignature`、`core.quotePath=false` | 全部命令 | 會啟動外部程式或改變輸出 |
| SHA-256、reftable、partial clone、`worktreeConfig` 等 extensions；`objects/info/alternates` | 全部命令 | 格式不支援 |
| 不認得的 `GIT_*` 環境變數 | 全部命令 | 保守 |
| 全域旗標不是 `-C`／`--no-pager`（例如 `-c`） | 該次呼叫 | 不解析 |
| 任何 `filter.*` 設定（含 Git LFS 的全域安裝）、`core.autocrlf` 為 `true`／`input`、`core.attributesFile` | `add`、`commit`、`switch`、`checkout`、`worktree add`；後兩者還有 `status`／`diff` | 不執行 filter 與換行轉換 |
| `diff.*` 設定（例如 `diff.algorithm`） | `diff`、`show --stat` | 只實作預設演算法 |
| `log.date`、`log.decorate` 等 | `log`、`show` | 格式 |
| `core.excludesFile` | `status`（含未追蹤檔時） | 忽略規則 |
| hooks、`core.hooksPath`、`gpgsign`、`commit.template`、進行中的 merge／rebase | 對應的寫入命令 | 不執行外部程式 |

這些判斷多半是「看到設定就整個放棄」，沒有看該設定是否真的影響這次命令。例如沒有任何 `.gitattributes` 使用 LFS 的 repo，也會因為全域的 `filter.lfs.*` 而不做原生 `commit`。

### 1.3 已知問題

| 議題 | 內容 | 說明什麼 |
|---|---|---|
| [#34](https://github.com/chrischeng-c4/rush/issues/34) | 不同 git 版本的 `index.lock` 訊息不同 | 要逐字相同，就要跟著每個安裝版本 |
| [#48](https://github.com/chrischeng-c4/rush/issues/48) | 原生 `switch` 失敗時已刪掉工作區檔案 | 寫入沒有「全部成功或全部不動」的保證 |
| [#49](https://github.com/chrischeng-c4/rush/issues/49) | `commit -m` 的訊息清理不同，commit hash 不同 | 細節規則多 |
| [#50](https://github.com/chrischeng-c4/rush/issues/50) | 忽略 `author.name` 等設定 | 設定面很廣 |
| [#51](https://github.com/chrischeng-c4/rush/issues/51) | 不執行 `reference-transaction` hook，也不回退 | hooks 清單不完整 |
| [#52](https://github.com/chrischeng-c4/rush/issues/52) | `fetch` 把 upstream 分支寫成 `not-for-merge` | 後續命令讀到不同的狀態 |

本次另外看到（沒有另開 issue）：

- **乾淨檢查漏掉修改，有資料遺失風險**（已另開 [#189](https://github.com/chrischeng-c4/rush/issues/189)；重現腳本 [`clean_check.sh`](native-git/clean_check.sh)）。`worktree_status_for_entry` 在 size 與 mtime 相符且 nsec 不為 0 時直接當作乾淨。這是兩個不同的缺口：
  - (a) **沒有比較 ctime。** 改寫內容、大小不變、mtime 還原（`cp -p`、`rsync -t`、`tar` 解壓、`touch -r` 之類會還原 mtime）時，官方 git 顯示 ` M`，rush 沒有。
  - (b) **沒有 racy 檢查。** 官方 git 對「檔案 mtime 不早於 index 寫入時間」的項目會改比內容。腳本用未來的 mtime 搭配 `core.trustctime=false` 構造出這個條件：官方顯示 ` M`，rush 沒有。自然發生需要在同一個時間戳內修改，APFS 是 ns 精度，機率很低。`worktree_apfs.rs` 的 clone 路徑已有 racy 與 ctime 檢查，`read.rs` 沒有。
  - 影響：`status`、`diff` 顯示沒有變更；`switch`／`checkout` 的乾淨檢查通過後覆寫檔案（已重現）；`worktree remove` 的乾淨檢查通過後刪掉整個 worktree（已重現）。`worktree add` 的 APFS clone 另有含 ctime 的檢查，漏掉的檔案改由物件寫出，不受影響。
- **原生 `status` 不回寫 index 的 stat 資料。** 檔案被 `touch`、解壓或複製後，官方 git 重算一次就寫回；rush 每次都重讀全部內容（6 萬檔：每次 2.7 CPU 秒，官方 git 之後每次 0.48 秒）。
- **`index.lock` 沒有 signal 清理**（讀碼，未做當機測試）。它靠 Rust 的 `Drop` 刪除，行程被 `SIGTERM` 終止時不會執行。rush 也不呼叫 `fsync`，但官方 git 預設的 `core.fsync` 同樣不 fsync loose object 與 index，`SIGKILL` 下兩者都會留下 lock。比較大的寫入風險是 `switch` 做到一半（#48）。（signal 清理已由 [#197](https://github.com/chrischeng-c4/rush/issues/197) 加上，設計見 [015](../issues/015-git-writes-and-network.md)。）

### 1.4 APFS worktree

做法：`worktree add` 時，目前的 worktree 與主 worktree 中「index 相符、stat 乾淨」的檔案用 `clonefileat` 複製，其餘解壓物件寫出。有 submodule 就整個回退；非 APFS 自動改用解壓。限制：受 1.2 的寫入條件約束，所以全域有 `filter.*` 時完全不會啟用。

實測（下表 CPU／經過時間，ms；trace 確認全部檔案都是 clone）：

| repo | 官方 git | rush + APFS | rush 不用 APFS | git `checkout.workers=0` |
|---|---|---|---|---|
| 250 檔、約 1.6 KB | 57／73 | 38／43 | 66／70 | 161／85 |
| 5,000 檔、約 1.6 KB | 631／1,583 | 633／1,234 | 1,263／2,141 | 1,250／676 |
| 60,000 檔、約 1.6 KB | 6,740／17,292 | 8,710／18,043 | 15,064／29,296 | 10,470／6,294 |
| 3,000 檔、約 50 KB | 748／950 | **374／427** | 3,962／4,718 | 1,339／443 |

- **收益取決於檔案大小。** 大檔案時 CPU 減半。大量小檔案時，逐檔 clone 並不比官方 git 寫檔便宜。
- 官方 git 只要開平行 checkout（改設定），大量小檔案時經過時間就比 APFS 版短，但 CPU 較多。
- 上表前三列的 repo 有歷史。另一輪量測（`bench.json`，同樣的 repo）中，中 repo 的經過時間方向相反（官方 770、rush 888 ms），大 repo 兩輪都是 rush 的 CPU 較高（7,476 對 6,292 ms）。小檔案的差距在波動之內或略輸。
- APFS clone 依設計不佔額外磁碟空間，本次沒有量。

## 2. 使用分布

來源是本機的 agent 對話紀錄，只取彙總數字（[`usage.py`](native-git/usage.py)）。三種 agent 共 194,035 次 shell 呼叫，其中 38,590 次（20%）含 git，合計 **77,219 次 git 呼叫**。紀錄最早到 2026-07-09，但各 agent 保留的期間不同，所以只看比例。解析是盡力而為，shell 變數與複雜引號可能分錯。

- 31% 的 git 呼叫接在 pipe 前面；13% 帶 `-C`，5% 帶 `-c`。

| 子命令 | 占比 | 原生執行占該子命令全部呼叫（最乾淨設定） |
|---|---:|---:|
| `diff` | 15.7% | 74% |
| `status` | 14.6% | 81% |
| `log` | 11.2% | 76% |
| `show` | 11.0% | 81% |
| `commit` | 5.6% | 41% |
| `fetch` | 5.5% | 92%（本機 remote；真實網路 remote 是 0） |
| `grep` | 4.9% | 28% |
| `add` | 4.5% | 40% |
| `rev-parse` | 4.4% | 91% |
| `push` | 3.8% | 42%（同 `fetch`） |
| `ls-tree` | 2.1% | 90% |
| `checkout`、`switch` | 3.4% | 6%、15% |
| `branch`、`ls-files`、`worktree` | 4.3% | 約 75% 以上 |
| 沒有原生實作（`merge-base`、`ls-remote`、`merge-tree`、`merge`、`apply`、`remote`、`rebase` 等） | 約 8% | 0% |

整體交給官方 git 的比例：

| 情境 | 交給官方 git |
|---|---:|
| 最乾淨設定，remote 在本機 | 37% |
| 最乾淨設定，`fetch`／`push` 走網路（依上列推算） | 44% |
| 加上常見設定（LFS、`autocrlf=input`、`excludesFile`、`diff.algorithm`、`log.date`） | 83%（走網路約 89%） |
| 全域設定含 `include`／`includeIf` | 100% |

重播方法（[`replay.py`](native-git/replay.py)）：出現 5 次以上的形式（涵蓋 92% 的呼叫），把引數換成測試 repo 的值，以 `RUSH_TOOL_STRICT=1` 執行。比例的分母是全部呼叫，沒重播到的算作未原生。

最常回退的單一形式（次數）：`add -A`（1,245）、`commit -qm`（996）、`commit -qam`（823）、`show $VAR`（737）、`-c … status --short`（677）、`diff --check`（605）、`push -q -u`（585+354）、`switch -q -c <start>`（528）、無旗標 `status`（418）。

## 3. 量測

環境：Apple M1 Max（10 核）、macOS 27.2.1、git 2.49.0（Homebrew）、rush 0.7.1（`5890618`，release）、gix 0.91.0。

**負載很高且不穩定**（1 分鐘 load 20–190，其他 session 在跑），所以絕對值偏高，尤其經過時間。兩邊在每一輪隨機交錯，表中是中位數。CPU 是子行程加其子行程的 user+system（`wait4`），**不含 fsmonitor daemon**。樣本數：讀取小／中／大 30／20／8，`switch` 10／6／4，`worktree add` 7／5／3。腳本 [`bench.py`](native-git/bench.py)，原始結果在 [`native-git/results/`](native-git/results/)。

repo 由 `git fast-import` 產生：小 250 檔／100 commit，中 5,000／2,000，大 60,000／5,000。10 個修改檔與 1 個未追蹤檔。

欄位：「官方」直接執行 git；「原生」`rush -c` 行程內；「轉呼叫」`rush -c` 加 `RUSH_EXTERNAL=1`；「調校」官方 git 加 untracked cache、commit-graph、index v4；「fsmonitor」官方 git 加 `core.fsmonitor`。格式為 **CPU／經過時間（ms）**。

### 小 repo

| 命令 | 官方 | 原生 | 轉呼叫 | 調校 | fsmonitor | gix 探針 |
|---|---|---|---|---|---|---|
| `rev-parse HEAD` | 6.8／9.5 | 3.9／6.3 | 9.8／12.8 | 6.8／9.4 | 7.0／9.3 | 3.8／6.2 |
| `status --short` | 9.4／12.8 | 6.8／9.5 | 12.7／16.2 | 9.7／12.6 | 9.2／20.9 | 5.6／8.3 |
| `diff` | 9.8／12.5 | 6.2／8.9 | 13.0／16.2 | 9.9／12.4 | 9.7／15.7 | — |
| `log --oneline -20` | 9.9／12.7 | 5.1／7.9 | 13.4／17.2 | 9.8／12.7 | 9.9／13.0 | 4.7／7.4 |
| `show HEAD:path` | 7.2／9.2 | 3.9／6.0 | 10.0／12.7 | 7.3／9.6 | 7.4／9.6 | — |
| `grep -n` | 24.5／12.4 | 9.7／12.1 | 26.4／16.3 | 23.8／12.8 | 24.5／14.9 | — |
| `add` 一個檔 | 11.0／15.9 | 5.7／11.1 | 15.5／24.4 | | | |
| `commit -q -m` | 16.2／19.6 | 4.6／6.8 | 18.7／22.7 | | | |
| `switch` | 16.4／19.9 | 9.3／12.0 | 19.6／23.9 | | | |
| `fetch`（本機、已最新） | 35.1／41.7 | 3.8／5.9 | 37.6／44.8 | | | |

`/usr/bin/git`（Apple 的轉接程式）的 `rev-parse` 是 12.7／16.9，約為直接執行 Homebrew git 的兩倍（兩者版本也不同）。

### 中 repo

| 命令 | 官方 | 原生 | 轉呼叫 | 調校 | fsmonitor | gix 探針 |
|---|---|---|---|---|---|---|
| `rev-parse HEAD` | 7.7／14.6 | 4.2／10.6 | 11.1／20.4 | 7.6／14.1 | 7.5／15.5 | 4.5／12.6 |
| `status --short` | 49／31 | 47／**56** | 51／36 | 43／26 | 11／35 | 29／36 |
| `diff` | 45／22 | 23／**27** | 47／25 | 42／21 | 13／17 | — |
| `log --oneline -20` | 8.0／11.3 | 4.9／8.0 | 10.8／14.9 | 8.1／11.6 | 7.7／11.1 | 3.8／7.1 |
| `grep -n` | 372／88 | 183／**192** | 365／87 | 375／91 | 370／104 | — |
| `add` 一個檔 | 11.1／14.4 | 8.2／11.5 | 14.3／18.4 | | | |
| `commit -q -m` | 45／30 | 13／16 | 50／33 | | | |
| `switch` | 56／29 | 36／**40** | 57／33 | | | |
| `fetch`（本機、已最新） | 50／68 | 5.8／12.0 | 54／72 | | | |

### 大 repo

| 命令 | 官方 | 原生 | 轉呼叫 | 調校 | fsmonitor | gix 探針 |
|---|---|---|---|---|---|---|
| `rev-parse HEAD` | 6.6／13.9 | 3.8／10.9 | 9.5／17.5 | 6.5／13.8 | 6.5／13.9 | 4.0／11.1 |
| `status --short` | 566／158 | 545／**562** | 567／162 | 455／87 | **19／35** | 284／294 |
| `status -uno` | 480／81 | 266／**277** | 468／85 | 452／82 | 15／34 | — |
| `diff` | 505／88 | 199／**209** | 495／92 | 464／86 | 17／34 | — |
| `log --oneline -20` | 9.2／17.2 | 5.6／13.4 | 11.9／20.7 | 8.5／16.6 | 8.7／16.6 | 4.5／12.1 |
| `grep -n` | 4,842／1,124 | 2,370／**2,441** | 4,894／1,097 | 4,983／1,084 | 4,931／998 | — |
| `add` 一個檔 | 34／41 | 45／56 | 37／44 | | | |
| `commit -q -m` | 424／148 | 111／127 | 426／173 | | | |
| `switch` | 552／164 | 495／**814** | 491／169 | | | |
| `fetch`（本機、已最新） | 45／79 | 5.1／11.8 | 49／96 | | | |

粗體是原生在經過時間上明顯較慢，或 fsmonitor 的大幅改善。

### 多個 agent 平行

`status`、`diff --stat`、`log` 混合，同一個 repo。格式為每秒完成數／p95 ms。

| repo、併發 | 官方 | 原生 | 轉呼叫 | 調校 |
|---|---|---|---|---|
| 小 ×32 | 349／144 | **412／94** | 220／183 | 254／135 |
| 中 ×32 | 147／341 | 153／339 | 150／350 | 177／316 |
| 大 ×32 | 25／1,129 | 17／**3,002** | 24／1,073 | 28／742 |

中、大 repo 在併發下原生沒有優勢，大 repo 明顯較差。這組每格只跑一批（小、中 192 次，大 64 次），在上述負載下只能當方向。

### 只改設定能拿到的

這些不能算成重寫的收益：

- **fsmonitor**：大 repo 的 `status`／`diff` 從 500 ms CPU 級降到 20 ms 級。代價是每個 repo 一個常駐程序；目前開了它 rush 會**全部**回退。對 `grep`、`rev-parse`、`log` 沒有幫助。
- **untracked cache + index v4 + commit-graph**：大 repo `status` 的經過時間 158 → 87 ms；`log -20` 幾乎沒差。
- **`checkout.workers=0`**：大量小檔案的 `worktree add` 經過時間約減為三分之一，CPU 增加。

## 4. 時間花在哪裡，上限多少

| 項目 | 小 | 中 | 大 | 依據 |
|---|---:|---:|---:|---|
| 官方 git 行程啟動到做完最簡單的事（CPU ms） | 6.8 | 7.7 | 6.6 | `rev-parse` |
| 轉呼叫比原生多花的（CPU ms） | 5.9 | 6.9 | 5.7 | `rev-parse`，即多開一個行程 |
| 讀 index（ms） | — | 0.4 | 3.1 | `GIT_TRACE2_PERF` |
| 比對工作目錄 stat（經過 ms） | 0.8 | 7 | 66 | 同上，平行 preload |
| 找未追蹤檔（經過 ms） | 0.5 | 7.5 | 75 | 同上 |
| 解壓物件並寫出（CPU ms） | 28 | 630 | 6,350 | 不用 APFS 與用 APFS 的差，含寫檔 |
| hooks | 沒量：由使用者的程式決定，rush 一律回退 | | | |
| 網路 | 沒量：相對於本機的幾毫秒通常大得多，原生省不到 | | | |

shell 回退：`git` 原生不接手時，rush 直接執行官方 git，不會回到 zsh，所以成本就是上表第二列。

### 每次省多少：兩種基準

CPU ms，小 repo：

| 命令 | rush 原生 | rush 轉呼叫官方 git | 直接執行官方 git | 對轉呼叫省 | 對直接執行省 |
|---|---:|---:|---:|---:|---:|
| `rev-parse HEAD` | 3.9 | 9.8 | 6.8 | 5.9 | 2.9 |
| `status --short` | 6.8 | 12.7 | 9.4 | 5.9 | 2.6 |
| `diff` | 6.2 | 13.0 | 9.8 | 6.8 | 3.7 |
| `log --oneline -20` | 5.1 | 13.4 | 9.9 | 8.3 | 4.8 |
| `show HEAD:path` | 3.9 | 10.0 | 7.2 | 6.1 | 3.2 |

agent 已經用 rush 當 shell 時，相關的基準是「轉呼叫」。和完全不用 rush 比，看「直接執行」。

### 上限

**上限**＝使用分布 × 每次的 CPU 差（[`savings.py`](native-git/savings.py)）。假設所有呼叫都能原生，沒量到的命令只算行程啟動的差。總量是全部紀錄期間（2026-07-09 至 12-21）的 77,219 次，**不是每天**。每天的量用 [`usage.py`](native-git/usage.py) 依時間戳另算（[`results/daily.json`](native-git/results/daily.json)）：

| 期間 | 有紀錄的天數 | 每天平均 | 中位數 | p90 | 最多 |
|---|---:|---:|---:|---:|---:|
| 全部 | 113 | 698 | 196 | 2,013 | 8,527 |
| 最近 30 天 | 28 | 1,874 | 710 | 7,057 | 8,527 |
| 最近 7 天 | 7 | 3,328 | 2,205 | 8,527 | 8,527 |

量在增加，而且較舊的紀錄有些已經清掉，所以用最近 30 天當基準、7 天當偏高的情境。對「轉呼叫」的上限：

| repo 大小 | 77,219 次合計（CPU 秒） | 每次平均 | 每天（30 天均量） | 每天（7 天均量） | 最乾淨設定已省 | 常見設定已省 | 其中 `grep` |
|---|---:|---:|---:|---:|---:|---:|---:|
| 小 | 594 | 7.7 ms | 14 | 26 | 316 | 59 | 63 |
| 中 | 1,503 | 19 ms | 36 | 65 | 642 | 243 | 695 |

對「直接執行官方 git」的上限較低：小 repo 356 秒（4.6 ms／次，每天 9 秒），中 repo 1,331 秒（17 ms／次，每天 32 秒）。

讀法：

- 這是 CPU 秒，10 核機器上不等於等待時間。
- 大 repo 不列總數：它幾乎全部來自單執行緒的 `grep` 與 `diff` 少用 CPU，但等待時間反而較長（`grep` 2,441 對 1,124 ms）。平行化之前不應算成「更快」。
- 網路命令算在內的部分實際拿不到（要自己實作傳輸）。
- 讓現有實作在常見設定下生效，可多拿的約是中 repo 400 秒／77,219 次，即 30 天均量下每天約 10 CPU 秒。
- 這些是單機、負載很高時的量測乘上使用分布，只能當數量級。

## 5. 相容與安全清單

官方 git、IDE 與 rush 同時使用同一個 repo 時：

| 項目 | rush 現況 | 要求 |
|---|---|---|
| loose object | 讀寫 SHA-1；暫存檔後 `rename` | 維持 |
| pack、idx、delta | 讀；不寫 pack | 寫 pack、gc、repack 交給官方 |
| multi-pack-index、bitmap、commit-graph | 不依賴 | 可忽略，不可寫壞 |
| index v2–v4 | 讀 2–4；`switch` 遇 v4 回退 | 不認得的必要 extension 回退；寫回時不可遺失資料 |
| split、sparse index、FSMN | 回退 | 維持回退 |
| loose refs、packed-refs、reflog | 讀寫；`<ref>.lock` + `rename` | 多個 ref 的更新要能全部成功或全部不動 |
| reftable、SHA-256 | 回退 | 官方 git 規劃在 3.0 改預設，屆時原生路徑會失效（依 gitoxide 的清單，非本次查證） |
| worktree | 讀寫 `.git/worktrees` | `gc` 同時進行時的行為要測 |
| `index.lock` | `O_EXCL`；衝突回 128 | 加 signal 清理；讀取命令不可等鎖 |
| 當機復原 | 沒有 `fsync`；`switch` 可能做到一半（#48） | 先寫物件、再 index、最後 ref；決定是否依 `core.fsync` |
| 設定 | 自寫解析器 | `include`、`includeIf`、多值、`-c` 要正確 |

**永遠交給官方 git 的形式**（2026-12-21 的範圍，已由 [028](../issues/028-git-native.md) 取代）：任何會執行 hooks 的寫入；GPG／SSH 簽章與驗證；會觸發 filter（含 LFS）的 checkout 與 add；credential helper 與所有 SSH／HTTPS 傳輸；`merge`、`rebase`、`cherry-pick`、`revert`、`stash`、`am`、衝突狀態下的任何寫入；`gc`、`repack`、`maintenance`、`fsck`；submodule 的遞迴操作；partial clone 的補抓；`git lfs` 等外部子命令。

**驗證方式**：

- 可以在本機跑官方的測試套件（`t/` 下約 1,060 個腳本），不納入 repo。`GIT_TEST_INSTALLED` 指到一個把呼叫轉給 `rush -c` 的包裝即可。**本次沒有試跑。** 兩個已知障礙：測試環境設了許多 rush 不認得的 `GIT_*`，會全部回退（需要只供測試的開關）；需要先建置 git 原始碼。
- 寫入的比對只在一次性 repo 的兩份副本上各跑一次，比對 stdout、stderr、結束狀態、refs、index、`git fsck`。**不可在使用者的 repo 上為了比對而重跑寫入。**
- 要加故障注入：在每個寫入步驟中斷行程，之後官方 git 必須能正常使用該 repo。

### 授權

- git 是 **GPL-2.0-only**（`COPYING` 開頭的聲明）；`xdiff/` 是 LGPL-2.1+。rush 是 MIT。逐段移植或翻譯官方程式碼會讓衍生部分受 GPL 約束。
- 可行做法：依公開的格式文件（`Documentation/gitformat-*`）與黑箱行為測試獨立實作，或使用 MIT／Apache 的程式庫。執行官方測試套件不影響授權。
- **要做一次來源檢查（低度疑慮，[#195](https://github.com/chrischeng-c4/rush/issues/195)）。** `src/git/read.rs` 有一處註解用 git 的 `wt-status.c` 說明輸出順序，`--stat` 的 `scale_linear` 與 git `diff.c` 的函式同名、行為相同（公式寫法不同）。要輸出逐字相同，相同的算術在所難免。本次沒有逐行比對。做法：
  - **時間**：任何會動到 `read.rs` 的工作之前。唯一的例外是 [#189](https://github.com/chrischeng-c4/rush/issues/189)（PR #191）：它修資料遺失，只加乾淨檢查，不依賴也不擴充待查的程式，不等授權檢查。
  - **比對**：一個不寫實作的 session 唯讀比對這兩處與官方原始碼，只回報是否有逐段相似。
  - **如需改寫**：由另一個沒讀過 git 原始碼的 session，依格式文件與黑箱測試重做；註解改成描述行為，不引用官方檔名。用官方 git 對 `--stat` 的比例縮放做交叉測試。
  - **結果**：比對結果交給維護者。

## 6. 方案比較

| | A 擴充現有 | B gitoxide | C 全部重寫 | D daemon 快取 | E 官方 git + 設定 |
|---|---|---|---|---|---|
| 新增程式量（估計） | 階段 0–2：1.4–2.9 千行；到階段 4：3.2–6.4 千行 | 接合 2–4 千行，仍要自寫大部分命令輸出 | 長尾部分 4–9 萬行（算法見下） | 2–4 千行 | 數百行 |
| 新相依 | 無 | 約 100 個 crate | 無或少 | 無 | 無 |
| 授權 | MIT | MIT／Apache-2.0 | MIT，來源管理壓力最大 | MIT | 不涉及 |
| 主要風險 | 正確性、設定語意 | 上游變動、功能缺口 | 寫入遺失資料、永遠追不上官方 | 快取過期給出舊答案 | fsmonitor 常駐程序的資源 |
| 速度收益 | 中 repo 上限每天約 36 CPU 秒 | 與 A 相近（推測） | 比 A 每天多不到 1 CPU 秒（估計） | 小：index 只占 3 ms | 大 repo `status` 最多快一個量級以上 |

### 方案 C：全部重寫、資料結構不變、保留 APFS worktree

這是原本提出的方向。資料結構不變與保留 APFS 都做得到：`src/git/` 已經直接讀寫官方格式，APFS clone 也已經接在上面。問題只在工作量與相容性。

**行數怎麼估。** 把 git/git 主線 commit `be38539fbd77`（2026-12-19）的原始碼（只數行數）中，目前沒有原生實作的主要部分分組相加：

| 部分 | 主要檔案 | git C 行數 |
|---|---|---:|
| 歷史改寫：merge、rebase、cherry-pick、revert、stash、apply、am | `merge-ort.c`、`sequencer.c`、`apply.c` 等 | 27,000 |
| 傳輸：fetch、push、clone、pull、HTTP／SSH、credential | `transport*.c`、`fetch-pack.c`、`http.c` 等 | 24,000 |
| 寫 pack 與維護：pack-objects、repack、gc、commit-graph | `builtin/pack-objects.c`、`builtin/index-pack.c` 等 | 19,000 |
| checkout／reset、filter、hooks、簽章、submodule | `unpack-trees.c`、`convert.c`、`submodule.c` 等 | 17,000 |
| 合計 | | 約 87,000 |

假設 Rust 版是 C 行數的 0.5–1 倍（假設，沒有實測換算率），約 **4–9 萬行**，不含 diff 引擎與 refs 的補強和測試。整個 git 的 `*.c` 與 `builtin/` 約 32 萬行。目前 rush 的非測試 git 程式約 9,700 行；A 做完階段 4 的總量約 1.3–1.6 萬行。C 包含 A，再加長尾部分，總量約 5.3–11 萬行。總量對總量，C 是 A 的約 3–8 倍。

**長尾命令怎麼測。** 官方 `t/` 有約 1,060 個腳本，檔名含 merge 85 個、rebase 38、apply 42、cherry-pick／revert 18、stash 8（有重疊）。除了跑這些，還需要：

- 同一個 repo 的兩份副本，各跑官方與 rush，比對 refs、index（含衝突 stage）、工作目錄、reflog、`MERGE_HEAD`／`sequencer/` 等狀態檔與 hooks 的呼叫紀錄。
- 交接測試：rush 停在衝突，官方 `--continue`／`--abort` 能接手；反向亦然。
- 故障注入：每個寫入步驟中斷行程，之後 `git fsck` 通過、沒有遺失未提交的內容。

**可以分階段逼近 C。** 每個命令在通過上述測試前都回退官方 git，所以不必一次換掉。A 就是第一段：

| 段 | 範圍 | 進入下一段的條件 |
|---|---|---|
| C1 | A 的階段 0–4（讀取與常用寫入） | 寫入在故障注入下不遺失資料；`include` 與常見設定下原生比例達標 |
| C2 | checkout／reset／restore、filter、hooks、簽章 | 相關 `t/` 腳本全過 |
| C3 | stash、cherry-pick、revert、merge、rebase、apply | 交接測試全過；真實遙測顯示值得 |
| C4 | 寫 pack、傳輸、gc | 只有在目標是「不需要安裝官方 git」時才做 |

**取捨（決定：不做 C）。** 以速度為目標不划算：C2–C3 換到的是約 2% 的呼叫，而且這些命令多半要執行 hooks，行程啟動省下的比例很小。以「完全取代 git」為目標則可以照上表走，但 AGENTS.md 的 P0 規則是「勿為追求內建率重寫整套 CLI」，需要像 `gws`、`gh`／`glab` 那樣由維護者指定為例外，並接受長期追官方版本的成本。

### 方案 B：gitoxide

版本依 2026-12-21 查到的最新穩定版 0.91.0。實測（只開 `status,revision,blob-diff,sha1`，做 `rev-parse`、`status`、`log` 的小探針）：

- 執行檔 2.8 MB，空的 Rust 程式 0.30 MB；rush 目前 4.3 MB。加入 rush 的實際增量預期小於 2.5 MB（估計）。
- 冷編譯 CPU 約 197 秒（高負載下經過 335 秒）。要求 Rust 1.95。
- `rev-parse`、`log` 與 rush 原生相近。大 repo `status` 的 CPU 是 284 ms（rush 545），經過 294 ms（rush 562、git 158）。探針的輸出格式與 git 不同，只比工作量。

能力（依主線 `crate-status.md` 與 0.91.0 原始碼，查詢日 2026-12-21）：

- **優點**：`gix-config` 原生解析 `include` 與 `includeIf`（`gitdir`、`gitdir/i`、`onbranch`、`hasconfig`），正是 0% 原生比例的主因。已有低階 checkout、三方與 commit merge、worktree 新增、經網路的 fetch／clone。
- **缺口**：`push`、hooks 探索與執行、`checkout`／`switch`／`restore`／`reset` 的完整流程、merge 流程的狀態保存與 `--continue`、rebase、stash、apply、untracked cache、split／sparse index、reftable、簽章 commit。多是風險最高的寫入部分。

D 的判斷是推測：大 repo 的成本在 `lstat` 與走訪目錄（合計約 140 ms 經過時間），不在讀 index（3 ms）。快取要省掉掃描就得監看檔案系統，等於重做 git 已有的 fsmonitor。

## 7. 分階段計畫

行數與收益都是估計。每階段沿用 AGENTS.md 的順序（issue、docs、TDD、review）。收益以中 repo、30 天均量、對「轉呼叫」計。工作排在 epic [#193](https://github.com/chrischeng-c4/rush/issues/193)。

| 順序 | 範圍 | 議題 | 估計程式量 | 預期收益 |
|---|---|---|---|---|
| 1a 止血 | 寫入暫時交給官方 git（PR #191 合併後開始）；修乾淨檢查 | [#194](https://github.com/chrischeng-c4/rush/issues/194)、[#189](https://github.com/chrischeng-c4/rush/issues/189) | 100–300 行 | 不遺失資料 |
| — | 授權來源檢查（之後動到 `read.rs` 的工作都要等它；#189 例外） | [#195](https://github.com/chrischeng-c4/rush/issues/195) | — | — |
| 0 量真實比例 | 回退原因只記在本機 | [#196](https://github.com/chrischeng-c4/rush/issues/196) | 100–200 行 | 之後的決定有依據 |
| 1b 正確性 | `index.lock` 清理、#48–#52 | [#197](https://github.com/chrischeng-c4/rush/issues/197)、[#48](https://github.com/chrischeng-c4/rush/issues/48)–[#52](https://github.com/chrischeng-c4/rush/issues/52) | 400–900 行 | 無速度收益；逐一恢復原生寫入 |
| 2 讓它生效 | `include`／`includeIf`、設定只在實際影響時回退、大 repo 門檻、fsmonitor | [#198](https://github.com/chrischeng-c4/rush/issues/198)、[#199](https://github.com/chrischeng-c4/rush/issues/199)、[#200](https://github.com/chrischeng-c4/rush/issues/200)、[#201](https://github.com/chrischeng-c4/rush/issues/201) | 800–1,500 行 | 上限每天約 10 CPU 秒 |
| **停** | 上線 30 天後複查 | [#202](https://github.com/chrischeng-c4/rush/issues/202) | — | — |

驗收條件寫在各議題。

**順序的例外。** #189 排在授權來源檢查之前：它是資料遺失的修正，只加乾淨檢查，不依賴也不擴充待查的程式。其他會動到 `read.rs` 的工作仍要等 #195。

**階段 2 能把原生比例提高多少。** 由 `results/replay-*.json` 重算（[`savings.py`](native-git/savings.py)，分母是全部 77,219 次，`fetch`／`push` 用本機 remote）：

| 重播設定 | 研究當時 | 扣掉決定 2 暫停的命令後 |
|---|---:|---:|
| 最乾淨 | 62.8% | 54.9% |
| 常見設定 | 17.3% | 11.9% |

因此在寫入恢復之前，階段 2 在常見設定下的天花板是 54.9%，而且只有「新增的設定完全不影響輸出」時才到得了。實際上 `diff.algorithm`、`log.date`、`core.excludesFile` 會改變一部分命令的輸出，這些仍要回退。影響多少形式取決於各形式是否印日期、是否產生 patch，本次沒有逐一判定，所以不設百分比目標。驗收改為逐形式比較兩種設定的重播結果（#199）；要訂數字目標，等 #196 的回退紀錄。

**不做的部分，除非複查過關。**

| 階段 | 範圍 | 估計程式量 |
|---|---|---|
| 3 不比官方慢 | `status`／`diff`／`grep` 平行化、回寫 index stat | 800–1,500 行 |
| 4 高頻形式 | `add -A`、`commit -qm`／`-am`／`-F`、`diff --check`、無旗標 `status` 等 | 1–2 千行 |

擴充門檻：本機紀錄估出「還能省的部分」超過每天 100 CPU 秒（約每天 5,000 次以上且多落在中型以上 repo）。100 秒是判斷值，不是量出來的；依研究當時的數字（全部原生的上限約每天 36 秒）不成立。

階段 2 本身的 CPU 收益也小。做它的理由是現有約 1 萬行在有 `includeIf` 的機器上完全沒用。

## 8. 已決定

> 第 1、6 項已由 2026-12-23 的決定取代：改為完整重寫，網路命令在最後一個階段改為原生。第 3、4 項是過渡做法。見 [028](../issues/028-git-native.md)。

以下由維護者在 2026-12-21 決定。

| # | 事項 | 結果 | 理由 |
|---|---|---|---|
| 1 | 方向 | 修正確性，做到階段 2，然後停；每天還能省超過 100 CPU 秒再決定是否擴充。不做全部重寫 | 依實際呼叫量，收益不足以支持重寫 |
| 2 | 正確性修好前的原生寫入 | `switch`、`checkout`、`worktree remove`、`commit`、`fetch` 交給官方 git，各命令修好並測過後恢復 | 已知錯誤在寫入路徑，可能遺失資料 |
| 3 | 大 repo | 超過檔案數門檻就交給官方 git，門檻依量測決定 | 單執行緒的原生實作在大 repo 較慢 |
| 4 | 開了 fsmonitor 的 repo | 只有 `status`、`diff` 交給官方 git | 其他命令不需要掃工作目錄 |
| 5 | gitoxide | 不引入；之後可以只評估 `gix-config` | 缺口在寫入部分，而 `include` 解析是它用得上的地方 |
| 6 | 網路命令 | 永遠交給官方 git | 網路時間遠大於行程啟動，原生省不到 |
| 7 | 授權來源檢查 | 下一階段開始前，由沒寫實作的 session 檢查有沒有抄錄 GPL 的官方程式 | rush 是 MIT，git 是 GPL-2.0-only |
| 8 | 回退原因紀錄 | 只存本機，不記引數與路徑 | 避免收集私人內容 |

## 重跑方式

```sh
export CARGO_TARGET_DIR=/tmp/cargo-target/rush-native-git
cargo build --release --locked --bin rush
bin="$CARGO_TARGET_DIR/release/rush"
sh docs/research/native-git/clean_check.sh "$bin"   # #189 的重現
python3 docs/research/native-git/usage.py /tmp/usage.json docs/research/native-git/results/daily.json
python3 docs/research/native-git/replay.py "$bin" /tmp/usage.json /tmp/replay-work /tmp/replay.json
REPLAY_CONFIG=typical python3 docs/research/native-git/replay.py "$bin" /tmp/usage.json /tmp/replay-work2 /tmp/replay-typical.json
python3 docs/research/native-git/bench.py "$bin" /tmp/bench-work /tmp/bench.json
python3 docs/research/native-git/bench.py "$bin" /tmp/bench-work /tmp/bench-writes.json --sizes small,medium,large,bigfile --writes "commit -q -m,worktree add"
python3 docs/research/native-git/savings.py /tmp/usage.json /tmp/bench.json /tmp/bench-writes.json /tmp/replay.json /tmp/replay-typical.json
```

gix 探針不在 repo 內（不新增相依）。`results/` 的 `usage.json` 只留出現 5 次以上的匿名形式，另附各子命令的總次數，供 `savings.py` 重算第 4 節；`daily.json` 只有每日呼叫次數的統計值。
