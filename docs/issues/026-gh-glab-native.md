# 026 gh 與 glab 完整原生支援

**版本 1.0 · 2026-12-20 · P0**　GitHub epic [#122](https://github.com/chrischeng-c4/rush/issues/122) · 本文件 [#123](https://github.com/chrischeng-c4/rush/issues/123) · [索引](README.md)

本文件是規格與設計。工作項目、順序、驗收條件和進度只記在 GitHub：[#122](https://github.com/chrischeng-c4/rush/issues/122) 與它的 sub-issue。

## 1. 範圍與定義

2026-12-20 維護者決定：`gh` 與 `glab` 100% 由 rush 原生支援，沒有安裝原版的機器上 agent 和人都能照常使用。這是「不重寫整套 CLI」的例外，與 `gws`（[024](024-gws-native.md)）相同。理由是要能不安裝原版就使用；CPU 節省不是判斷依據（`glab` 的用量很低，見 epic）。

「100%」的定義與 epic 一致：

- 對照版本固定為 [`gh` 2.72.0](https://github.com/cli/cli/tree/v2.72.0)（174 個公開末端指令）與 [`glab` 1.106.0](https://gitlab.com/gitlab-org/cli/-/tree/v1.106.0)（225 個公開末端指令；另有隱藏指令與別名，見覆蓋表），包含全部參數、別名、說明、登入和互動形式。換版本另開 issue（見 [11.3](#113-對照版本的更新時機)）。
- 原版自己會啟動的外部程式仍由 rush 啟動，不重寫，例如 `git`、`ssh`、`scp`、編輯器、瀏覽器、`cosign`、`kubectl`、`tofu`、Duo CLI、Orbit CLI 和 `gh` extension。
- 覆蓋率以指令和參數計算，由 [#124](https://github.com/chrischeng-c4/rush/issues/124) 的覆蓋表與測試決定，不以命中率代替。

**平台。** 現有的 daemon 端 `gh`／`glab` 程式只支援 macOS。「100%」以 macOS 為準，Linux 維持交給原版，需要時另開 issue（維護者 2026-12-20 決定，[11.4](#114-100的平台範圍)）。

各 sub-issue 直接引用 [#122](https://github.com/chrischeng-c4/rush/issues/122) 的 9 條共用驗收條件，本文件不重抄。指令清單與分組見各 sub-issue。

## 2. 目前的實際狀況

依 2026-12-20 的原始碼（`src/gh.rs`、`src/glab.rs`（#125 之後是 [`src/gh/`](../../src/gh)、[`src/glab/`](../../src/glab)）、[`src/shell.rs`](../../src/shell.rs)、[`src/daemon.rs`](../../src/daemon.rs)、[`src/guard.rs`](../../src/guard.rs)）。

### 2.1 已原生的形式

| 工具 | 讀取 | 寫入 |
|---|---|---|
| `gh`（13 個指令） | `api`（GET、GraphQL query）、`issue view`／`list`、`pr view`／`list`／`checks`／`diff` | `api`（其他方法、GraphQL mutation）、`issue comment`／`create`／`edit`／`close`、`pr create`／`merge` |
| `glab`（10 個指令） | `api`、`mr view`／`list`、`issue view`／`list` | `api`、`mr create`／`merge`、`issue create`／`close`／`note` |

各指令與參數目前的狀態以[覆蓋表](../../tests/forge/status/)為準（[6.1](#61-覆蓋表)）。[#124](https://github.com/chrischeng-c4/rush/issues/124) 對照原版時看到，這些形式目前沒有一個和原版完全相同，所以全部標示為「部分」：

- 寫入的請求不同：`gh` 的 `issue`／`pr` 原版走 GraphQL，rush 走 REST；`gh api` 的 `Accept` 等標頭不同；`glab` 的 `api`、`issue create`、`mr create`、`mr merge` 部分案例也不同。`glab issue close`、`issue note`、帶標籤的 `issue create`、帶參數的 `mr merge` 案例，寫入請求和原版相同，只少了寫入前的讀取。讀取的請求不同不算差異。
- 讀取遇到錯誤時，rush 的訊息和原版不同（repo 或 project 不存在的案例）。
- `gh api`、`glab api` 收到 4xx 時，原版把回應內文印到 stdout，rush 沒有。`gh api --paginate` 的陣列，原版合併成一個，rush 直接串接。`--include` 的狀態列與標頭格式不同。
- `glab` 的 `-F json`／`--output json`，原版輸出完整的物件，rush 輸出 API 的原始 JSON。`glab issue list -F json` 原版印表格（`-F` 是 `--output-format`），rush 印 JSON。
- rush 接受原版沒有的參數：`glab mr list --state`、`glab issue list --state`、`glab mr view --output-format`。原版回 `Unknown flag`。
- 成功的寫入少了原版印在 stderr 或 stdout 的訊息（例如 `gh issue close` 的 `✓ Closed issue`、`glab mr merge` 的 `✓ Merged!`）。`glab issue note` 印出的網址主機取自 `GITLAB_HOST`，不是回應的 `web_url`。

上列由各 `gh`／`glab` 指令群組的 issue 修正，本節不另外排程。

每個指令只接手部分參數組合。欄位與分頁上限見 [daemon](../daemon.md#a-native-read-is-complete-or-it-is-not-answered)，寫入形式見 [016](016-gh-writes.md) 與 [018](018-glab.md)。

### 2.2 交給原版的情況

- rush 在互動模式，或內建工具停用。
- stdout 是終端機。
- `RUSH_EXTERNAL=1`。
- 上表以外的指令、不認識的參數、缺少 `--title`／`--body` 等會開啟提示或編輯器的形式、檔案參數是 `-`（stdin）。
- `gh`：`--template`、`--web`；`--jq` 超出 [006](006-jq-subset.md) 子集或用在 `pr diff`；`*.ghe.com` 與 `github.localhost`；repo 的主機與 `GH_HOST`（預設 github.com）不同。
- `glab`：主機不是 `GITLAB_HOST`，或（未設定時）不是 gitlab.com 也不在 `config.yml` 的 `hosts`。
- daemon 不可用、取不到 token、回應超過 16 MiB 或超過分頁上限。寫入請求一旦送出就不再交給原版（[daemon](../daemon.md#a-gh--glab-write-runs-at-most-once)）。

### 2.3 登入怎麼取得

| 工具 | 順序 |
|---|---|
| `gh` | github.com 用 `GH_TOKEN`、`GITHUB_TOKEN`；其他主機用 `GH_ENTERPRISE_TOKEN`、`GITHUB_ENTERPRISE_TOKEN`。沒有時 daemon 執行原版 `gh auth token --hostname <host>` |
| `glab` | `GITLAB_TOKEN`、`GLAB_TOKEN`；沒有時 daemon 讀 `config.yml` 的 `hosts.<host>.token`，再沒有就執行原版 `glab auth status --hostname <host> --show-token` |

上表中由 daemon 執行的原版，是用戶端在呼叫端的 `PATH` 找到並檢查過的那一個：請求帶它的絕對路徑，daemon 再檢查一次才啟動，不合格就當作沒有登入。呼叫端沒有安裝、或舊版用戶端沒有帶路徑時，才用 daemon 自己的 `PATH`（[#341](https://github.com/chrischeng-c4/rush/issues/341)，細節見 [daemon](../daemon.md#which-program-the-daemon-runs-for-a-login)）。

上表是現況。`glab` 這一列讀取的環境變數清單與 [1.106.0 的定義](https://gitlab.com/gitlab-org/cli/-/blob/v1.106.0/internal/config/schema.go)不完全相同（原版的 token 變數是 `GITLAB_TOKEN`、`GITLAB_ACCESS_TOKEN`、`OAUTH_TOKEN`，原始碼中沒有 `GLAB_TOKEN`）。[#141](https://github.com/chrischeng-c4/rush/issues/141)、[#142](https://github.com/chrischeng-c4/rush/issues/142) 要依原版的全部變數與優先順序修正。

daemon 把取得的 token 只放在記憶體，最多 10 分鐘、32 筆；`hosts.yml`（`gh`）或 `config.yml`（`glab`）的修改時間改變即失效。所以現在沒有原版 `gh` 就無法用既有登入；`glab` 只在 token 明文存在 `config.yml` 時可以。OAuth token 的到期與更新目前沒有處理。

## 3. 架構

### 3.1 模組切分

改動前 `src/gh.rs` 約 5,600 行（用戶端解析、daemon 端執行、測試各約三分之一），`src/glab.rs` 約 3,500 行。目前新增一個指令要改同一個檔案的兩處分派，平行開發必然衝突。提議在 [#125](https://github.com/chrischeng-c4/rush/issues/125) 改成：

```
src/forge/            gh 與 glab 共用層
  spec.rs             指令表的型別：名稱、別名、參數、互斥、說明文字
  args.rs             解析、錯誤訊息、--help 與 help topics
  output/             表格、色彩、時間、Markdown、JSON、--jq、--template、pager
  prompt.rs           提示、確認、編輯器、瀏覽器
  http.rs             請求、分頁、速率限制、代理、CA、上傳下載
  rpc.rs              與 daemon 的協定、寫入的最多一次規則
  repo.rs             主機、git remote、目前分支
  store.rs            設定檔、keychain
src/gh/
  mod.rs              入口與指令登記表
  auth/ api.rs issue.rs pr_read.rs pr_write.rs run.rs repo.rs release.rs
  search.rs project.rs secrets.rs extension.rs codespace/ attestation/
src/glab/
  mod.rs  auth/ api.rs mr.rs issue.rs ci.rs repo.rs runner.rs stack.rs extras.rs
```

避免不同 issue 改同一個檔案的規則：

1. 每個指令群組一個檔案，內含自己的指令表、解析後的處理、輸出格式和單元測試。一個 sub-issue 只擁有自己的檔案。
2. [#125](https://github.com/chrischeng-c4/rush/issues/125) 一次建立所有空模組和 `mod.rs` 的登記。之後的 issue 不改 `mod.rs`、`shell.rs`、`daemon.rs`。
3. daemon 依指令 ID 分派到登記表，新增指令不需要新的 RPC op。`gh_read`／`gh_write`、`glab_read`／`glab_write` 的讀寫區分保留。
4. 共用層的修改獨立成小 PR 先合併，不混在指令群組的 PR 裡。
5. 測試一組一個檔案（`tests/gh_<群組>.rs`），覆蓋表一組一個檔案（[#124](https://github.com/chrischeng-c4/rush/issues/124)）。
6. [#125](https://github.com/chrischeng-c4/rush/issues/125) 讓 guard 與補全能由指令表登記（破壞性分類、補全資料），各組只改自己的檔案。guard 的最終判斷仍集中在 `src/guard.rs`，登記只能讓判斷變嚴，不能放寬。登記機制完成前，需要改 `src/guard.rs`、`src/form.rs`、`src/complete.rs` 的項目依序進行。`src/form.rs` 之後仍要改時同樣依序。
7. 搬移既有程式的重構先於任何指令群組，搬移前後的測試結果相同。

### 3.2 指令表

一份資料同時驅動解析、`--help`、補全、覆蓋表比對和「讀或寫」的分類。表裡沒有的指令或參數，在送出任何請求前交給原版。在 [#140](https://github.com/chrischeng-c4/rush/issues/140)、[#150](https://github.com/chrischeng-c4/rush/issues/150) 之前，沒有原版時這些形式得到找不到指令的錯誤（exit 127）。之後，有原版時交回，沒有時 rush 給出指明不支援部分的錯誤。表是編譯期的靜態資料，只在命令名稱是 `gh` 或 `glab` 時讀取。

### 3.3 輸出層

指令只產生資料列與欄位，格式由輸出層決定：終端機與非終端機的表格、`--json` 欄位投影、`--jq`、`--template`、色彩設定、寬度、相對時間、Markdown 與分頁程式。注意：

- `--jq` 與 `--template` 需要原版函式庫的完整行為（`gojq`、Go template）。現有 `src/jq.rs` 是子集；補齊是 [#125](https://github.com/chrischeng-c4/rush/issues/125) 的工作，且不得改變 shell 內 `jq` 的行為。
- 輸出必須可串流（分頁、logs、下載），不能都收成一個字串再回傳。現在的 16 MiB 回覆上限在 100% 目標下不能以「交給原版」收尾。

### 3.4 daemon 與用戶端行程

| 工作 | 行程 |
|---|---|
| 非互動、短時間的 API 讀寫 | daemon（沿用連線池與 token 快取） |
| 登入、提示、編輯器、pager、`watch`、串流 log、上傳下載、codespace 通道、啟動外部程式 | 用戶端 |
| 解析、`--help`、本機設定指令 | 用戶端 |

- 同一份執行程式可在兩邊跑。原版移除後不能依賴 daemon：daemon 不可用或版本較舊時，用戶端自己 `dlopen` 系統 `libcurl` 執行（`gws` 已採用，見 [024](024-gws-native.md#架構)）。這是對[路線圖 D4](../roadmap.md#7-待使用者決定)與 [daemon](../daemon.md)「只在 daemon 內載入 `libcurl`」的調整，只在上表需要時載入，其他命令的啟動成本不增加。
- 寫入一旦交給 daemon，用戶端不得自己再送一次。
- `gh`、`glab` 的 RPC 只傳呼叫端本來就有的輸入；憑證的規則見第 4 節。

### 3.5 憑證在哪個行程處理

| 工作 | 行程 |
|---|---|
| 非互動請求的設定檔與 keychain 讀取、OAuth refresh、token 快取 | daemon。daemon 不可用時，用戶端做同樣的事 |
| keychain 需要使用者授權 | 用戶端（只有它能回應）；無法回應時停止，不卡住 |
| `login`、`logout`、`refresh`、`switch` | 用戶端；改完通知 daemon 丟棄快取 |

原版也會改憑證，而且只改 keychain 時，設定檔的修改時間不一定改變（各指令是否改寫設定檔未查證）。所以除了修改時間和 10 分鐘上限，伺服器回 401 時丟棄快取並重讀一次；讀取可以重送一次，寫入不重送。

### 3.6 找出真正的原版

「交給原版」與執行 `gh auth token`、`glab auth status` 時，依呼叫端的 `PATH` 尋找，跳過 rush 的 shim 目錄，也跳過解析符號連結後是 rush 本身的檔案。找不到就回報找不到，不可遞迴呼叫 rush 自己。這是 [#125](https://github.com/chrischeng-c4/rush/issues/125) 與 [#140](https://github.com/chrischeng-c4/rush/issues/140)、[#150](https://github.com/chrischeng-c4/rush/issues/150) 的要求。

`RUSH_EXTERNAL=1` 的意思是使用原版。移除原版依賴後設了它卻找不到原版時，rush 不改用原生：stderr 說明 `RUSH_EXTERNAL=1` 而沒有原版，exit 127，不送出任何請求。

### 3.7 互動元件不影響 agent 路徑

- 是否互動只由原版的規則決定（stdin／stdout 是否為終端機、`GH_PROMPT_DISABLED` 等）。非互動時不建立提示、選單、pager 或色彩狀態，錯誤訊息與原版相同。
- `prompt` 與終端機格式是獨立模組，只從互動分支呼叫。不在啟動時做任何初始化，不加入 `rush` 啟動路徑的靜態建構。
- 互動畫面以 PTY 測試（[#125](https://github.com/chrischeng-c4/rush/issues/125)），不開視窗。
- 互動模式的 rush 也要能原生執行 `gh`／`glab`：工具在子行程執行，保留工作控制（[路線圖](../roadmap.md#4-每個內建命令與回退的規則)規則 7）。
- 不經 rush shell 直接啟動 `gh`、`glab` 的程式需要 shim，在 [#140](https://github.com/chrischeng-c4/rush/issues/140)、[#150](https://github.com/chrischeng-c4/rush/issues/150) 處理。

## 3A. #125 共用基礎的設計

### 3A.1 分批

#125 的內容（參數、說明、輸出、互動、連線、執行位置、登記）一次做完，審查範圍太大，而且互動與連線目前沒有任何指令會用到。第一批做指令群組開工前必須有的部分，其餘列為 #125 之下的後續：

| 批次 | 內容 | 理由 |
|---|---|---|
| 第一批 | 依群組拆檔、指令表登記、參數解析、guard 與補全的登記、找出真正的原版、用戶端行程執行、輸出的共用規則（終端機偵測、色彩設定、表格、截斷、相對時間） | 指令群組（#127–#131）一開工就要改這些地方，之後再改會讓平行的分支衝突 |
| 後續 A | `--jq` 完整 `gojq` 行為、`--template`、Markdown、分頁程式 | 各是獨立的相容性工作；第一個需要終端機輸出的指令群組開工前完成 |
| 後續 B | 提示、確認、編輯器、瀏覽器與它們的 PTY 測試 | 目前沒有原生指令會互動；終端機形式仍交給原版 |
| 後續 C | GitHub Enterprise、自架 GitLab、代理、自訂 CA、速率限制、分頁 | 需要各自的假伺服器案例；現有行為不變 |
| 後續 D | 各指令的 `--help` 與 help topics 文字 | 解析器已能回報「要求說明」；文字由各群組放進自己的指令表 |

### 3A.2 檔案與登記

```
src/forge/          共用層：spec.rs（指令表型別）、args.rs（解析）、registry.rs（查表、guard、補全）、
                    original.rs（找原版）、output.rs（終端機、表格、時間）、exec.rs（群組登記與執行位置）
src/gh/             mod.rs（入口、群組登記）、daemon.rs（daemon 端共用）、api.rs、issue.rs、pr.rs；
                    auth、run、repo、release、search、project、secrets、extension、codespace、
                    attestation 是空模組
src/glab/           mod.rs、daemon.rs、api.rs、mr.rs、issue.rs；auth、ci、repo、runner、stack、
                    extras 是空模組
```

每個群組檔案輸出一個 `GROUP`：指令表（路徑與別名、參數、互斥組、破壞性理由）、用戶端的 `build`（把解析結果做成請求；回 `None` 表示交給原版），以及 daemon 端依請求 `kind` 執行的 `read`、`write`。`mod.rs` 已登記全部群組，新增指令只改自己的群組檔案。

3.1 的 `spec.rs`、`args.rs`、`output/` 之外，`prompt.rs`、`http.rs`、`rpc.rs`、`repo.rs`、`store.rs` 由需要它們的後續批次建立。

### 3A.3 參數解析

規則比照原版使用的 cobra／pflag：`--x=y`、`--x y`、`-x y`、`-xy`、`-x=y`、短旗標合併（`-ab`）、`--flag=false`、清單型參數可重複並以逗號分隔、`--` 之後都是位置參數、重複的單值參數以最後一個為準。解析結果有三種：可執行、要求說明（`--help`／`-h`）、錯誤（未知參數、缺值、布林值錯誤、互斥參數；訊息與原版相同）。後兩種目前都在送出任何請求前交給原版。

### 3A.4 guard 與補全

- 指令表只能宣告「破壞性」。`src/guard.rs` 仍是唯一做最終判斷的地方：它把自己的判斷和登記的判斷取較嚴的一個，所以登記不能放寬任何既有規則。非破壞性的指令不影響判斷。
- 補全在既有的子指令清單上，加上指令表中的子指令與參數。只在互動模式呼叫。畫面樣式不變。

### 3A.5 找出真正的原版

依呼叫端的 `PATH` 尋找，跳過 `RUSH_SHIM_DIR`，也跳過解析符號連結後和目前執行檔相同的檔案。`gh`／`glab` 交給原版時用找到的路徑啟動；找不到就回報找不到（exit 127）。`RUSH_EXTERNAL=1` 而找不到原版時說明原因。沒有環境 token 時，查找結果以 `program` 欄位隨請求傳給 daemon。daemon 再檢查絕對路徑、檔名、標準目錄、一般檔案及非腳本，並排除 rush 與 shim，才執行 `gh auth token` 或 `glab auth status`。不合格時不改用 daemon 的 PATH。沒有帶 `program`（舊版用戶端或呼叫端找不到原版）時，daemon 依自己的 `PATH` 找，同樣跳過 rush。token 快取依實際程式、主機與設定目錄隔離。互動模式下交給原版時也用同一個查找。 查找依實際檔案身分排除 rush，並確認呼叫端有執行權限。命令替換與管線使用該次命令的 PATH。

呼叫端的登入來源依本次命令實際匯出的環境決定。暫時賦值優先，未匯出的值不送出，已移除的值也不送出。沒有主要 token 時依原有備援變數、主機與設定目錄規則選擇登入來源。此規則供 daemon 和用戶端執行共用。

### 3A.6 執行位置

原版存在時，daemon 不可用或回覆「交給原版」就照舊交給原版。原有的讀取回退允許原版重新讀取，應有完整輸出才回報成功。找不到原版時，只有確定 daemon 尚未開始 HTTP 讀取，用戶端行程才自己載入 `libcurl`，執行同一組函式。

讀取的回退回覆帶 `read_started`，在把 HTTP transfer 交給 libcurl 執行前為 `false`，可能已送出時為 `true`。已讀取部分分頁、讀取結果超出 daemon 回覆大小等情形，不能再由用戶端從第一頁開始讀。若 RPC 已送出但沒收到可辨識的完整回覆，也不能在本行程重讀。沒有原版可交付時回報找不到原版，結束狀態為 127，不印出不完整的讀取結果。

REST 分頁共用 Link 解析。逗號只在 URI 的 `<...>` 外及帶引號的參數值外分隔 Link 項目。保留 URI 原字串，只承認目前支援的獨立參數 `rel="next"`，不可把 URI 或其他參數值中的文字誤認為關係。無效的 Link 結構或互相矛盾的下一頁不能當成已讀完，也不能要求不明確的下一頁。交給既有的安全回退處理；尚未找到 next 且 Link 結構有效時，`glab` 繼續使用既有的 `X-Next-Page` 規則。解析後仍依既有同源檢查、頁數與回覆上限決定是否執行。已送出部分分頁時遵守上段的回退規則，不重新由用戶端讀第一頁。固定版原版在一些含引號的參數先於 next 關係或第二個 Link 標頭出現 next 的測試會停在第一頁。原生解析維持既有關係語法並讀完可辨識的 next，不將這些情形標示為已和原版完全相容。

只有 `gh api --paginate` 與 `glab api --paginate` 支援已確認的相對 next URI。依固定原版 gh 2.72.0、glab 1.106.0 的假伺服器測試，普通路徑、單斜線根路徑與僅有 query 的 URI 都接在所選 API base 後（以一個斜線分隔），不依目前回覆的 URL 解析。GitLab 已帶 `/api/v4` 的根路徑會和原版一樣接成兩個 `/api/v4`，GitHub Enterprise 的 `/api/v3` 亦同。保留 query 與 URI 的百分比編碼。此規則不適用 issue、pr 或 mr list 等其他指令。絕對 Link 仍用既有的同源檢查。不能確定為普通同源相對路徑（包括 scheme-relative、歧義 scheme 或 authority、點路徑、fragment）就安全回退，不調整 libcurl 的傳輸或 TLS 規則。不跟隨任何在該次分頁讀取的重導鏈曾離開原來源後出現的相對 Link，即使又重導回原來源。保留既有移除憑證及絕對 Link 的行為。資料大小、頁數上限、`X-Next-Page` 與已送出不得在本機重讀的規則不變。

`gh api` 的純讀 `--jq` 只對目前回覆的單一 JSON 文件求值，再依頁序合併各頁的輸出。固定版 `gh` 2.72.0 對兩頁數字 `1`、`2` 會各印一行，不能把原始內文直接接成 `12`。HTTP 200 等成功回覆的空白或空內文、多個頂層 JSON 值都視為讀取錯誤；HTTP 204 不求值，仍可成功。先完成當頁求值，才能跟隨已確認的下一頁，錯誤後不繼續讀。保留原始內文的總量、頁數、同源及回退限制。原始 JSON 內文的 16 MiB 上限與 daemon 序列化回覆上限分別計算；直接在用戶端求值時，filter 可以產生比原始內文更大的輸出，維持原有規則。原版會在後續頁面失敗時保留已輸出的前幾頁；目前 rush 維持聚合結果的契約，回報非零且不印出部分資料，也不重新送出已讀取的頁面。`--jq` 與 `--silent` 是原版互斥形式，原生在任何 HTTP 前交回。這一批只修正已支援的純讀 `gh api --jq`，不新增 filter 語法、不改 shell 的 `jq` 串流語意、既有其他指令的輸出及寫入路由。

`gh_read_v3` 保留上一批的單頁求值契約。固定原版 gh 2.72.0 的非互動 `--jq` 對每個頂層 null 結果（包括缺欄位）印一個換行，空字串也印一個換行，沒有結果則沒有輸出。字面字串 `null` 照常印出；陣列與物件內的 null 維持 JSON 值。這些規則只用於 gh 的既有 `--jq` 純讀輸出（API、GraphQL query、issue 與 pr 的已支援讀取），不改 shell `jq`、數字精度、其他格式語意或新的指令形式。

固定原版 gh 2.72.0 對巢狀 JSON 的字串（包括物件鍵）以 `\u0026`、`\u003c`、`\u003e` 表示 `&`、`<`、`>`，以 `\u2028`、`\u2029` 表示 Unicode 行及段落分隔符；DEL（U+007F）維持該字元。此編碼只用於物件及陣列內的字串；頂層 raw 字串仍維持既有輸出。對 API 內文和 filter 產生的字串均適用。不更動數字、鍵順序、null、TTY 或 shell jq。

依固定 gh 2.72.0 的 HTTP wire 對照及維護者決定，只有原始 UTF-8 與 JSON 語法有效的既有 `--jq` 讀取資料可進入 filter。解碼時，原始 JSON 字串中的長 escape `\u0000`–`\u0008`、`\u000c`、`\u000e`–`\u001f` 及 `\u0080`–`\u009f` （十六進位大小寫皆可）轉成 caret 記號（例如 U+001B → `^[`），實際 UTF-8 C1 字元亦同。短 escape `\b`、`\f`、`\t`、`\n`、`\r` 和長 escape 09、0a、0b、0d 保留。原版依 wire 拼法處理，即使長 escape 的反斜線本身被 escape 仍會轉換字面文字，反斜線數量照原本解碼；如果反斜線或字母 u 是另一個 Unicode escape 解碼產生，則不再次轉換。物件鍵同樣處理，鍵名重合以輸入最後的值為準，保留既有鍵順序。這在 filter 求值及 issue/pr 的欄位投影前完成；filter 自己產生的字元及投影後解碼不再處理。API、GraphQL query、issue/pr view/list/checks 的既有支援範圍維持。合法的未配對 surrogate escape 依原版解碼成 U+FFFD，保留緊接的非 low surrogate 內容；有效配對照常解碼。原始非法 JSON（含未 escape 的 C0、多份文件、錯誤數字語法、文件前置 BOM）或 UTF-8 一律非零，不再讀後續頁或交原版重讀，既有 204 無資料例外保留。原版可能接受非法資料，本批依維護者決定維持 Rush 的嚴格邊界；不調整數值精度、非 jq、寫入、glab 或獨立 jq。

用戶端對帶 `--jq` 的這些讀取使用 `gh_read_jq` 及整數欄位 `jq_output_version: 3`。新版 daemon 接受已知版本 1、2、3，並對三者使用目前正確的契約；較早 daemon 拒絕版本 3，尚未開始讀取才可依既有規則改由用戶端或原版執行。此操作同時要求已確認的當次代理設定與 jq 輸出版本；舊 daemon 不認識操作，支援此操作的 daemon 不認識輸出版本時也必須在查找登入或 HTTP 前拒絕。依既有確定未開始的回退規則才由用戶端或原版執行，未知或不完整回覆不可重新送出。新 daemon 接受原有 `gh_read`、`gh_read_v2`、`gh_read_v3`，並對既有支援的 jq 讀取給出正確輸出。後續 jq 輸出相容工作可更新欄位版本，不為每個格式改動新增操作名。

未送出 RPC、明確的 daemon 接收前拒絕（例如 `upgrading`、未知操作），以及尚無登入的固定回覆可安全改由用戶端執行。新代理協定的未知或不完整回覆不能假定沒有送出，即使有原版也不重送。新 daemon 的確定讀取回退帶有 `read_started`，保留原有的純讀回退規則。寫入只有確定沒有生效的回退才可交回；結果不明仍回報可能已完成，不重送。

連線的代理設定依本次命令實際匯出的環境決定，暫時賦值優先，未匯出或移除的值不會從程序或 daemon 的環境復活。遵循目前 macOS libcurl 實測的選擇：HTTP 只讀 `http_proxy`；HTTPS 依序讀 `https_proxy`、`HTTPS_PROXY`；兩者再依序讀 `all_proxy`、`ALL_PROXY`。`no_proxy` 優先於 `NO_PROXY`。這些變數的空值在選擇時與未設定相同，沒有選到代理就直接連線，未選到排除清單就使用空清單。實際主機排除仍由 libcurl 判斷。普通 HTTP 代理（含 HTTPS 請求的 CONNECT，HTTP scheme 不分 ASCII 大小寫）使用每次 transfer 的明確設定，不改程序環境或信任設定；本批不確認特殊代理協定或含帳密的代理 URI，這些形式在送出任何請求前回報安全的錯誤，不把設定值放進錯誤或遙測。固定原版的 localhost 自動直連與非 loopback 代理行為仍須完整對照，本批修正原生傳輸對呼叫端設定的一致性。

新用戶端使用明確承載代理設定的 forge RPC 操作。舊 daemon 會拒絕不認識的操作，確定未執行才交原版或改由本行程執行。未知回覆不代表沒有送出。舊用戶端仍可用原操作名稱，原有操作無法得知呼叫端的代理環境，維持原有行為。

### 3A.7 成本

指令表是唯讀靜態資料，只在命令名稱是 `gh`、`glab`（含 guard 判斷與互動補全）時讀取。不加啟動時的初始化。第一批沒有互動元件；`gh`、`glab` 的程式不引用行編輯器、互動模式、補全與歷史模組。終端機輸出規則在第一批還沒有指令使用，終端機形式仍交給原版。

### 3A.8 第一批改變的行為

- 解析器接受 pflag 的其他寫法（例如 `--head=x`、`-sd`），原本交給原版的部分形式改由 rush 執行。
- 仍交給原版：沒有 `-R`／`--repo` 的 `pr merge --delete-branch`（原版還會切換分支、刪本機分支），以及帶 `@me` 的 `issue list --assignee`。
- `pr list --head` 依分支名篩選。REST 的 `head` 參數只接受 `owner:branch`，其他值會被忽略。空字串等於沒有篩選。
- 找不到原版時，指令替換裡的 `gh`／`glab` 在開啟內建工具的子行程執行。

### 3A.9 量測（2026-12-22）

macOS、release 版、改動前（`da1e4e8`）與改動後交錯執行，每個腳本 2000 對，CPU 是 `wait4` 的 user＋sys，做兩輪：

| 腳本（`rush -c`） | 改動前 CPU 平均 | 改動後減改動前（95% 信賴區間） | 最大常駐記憶體中位數（前／後） |
|---|---|---|---|
| `true` | 2.33 ms | +0.001、−0.005 ms（±0.010） | 2640／2624 KiB |
| `echo`、`$(pwd)`、`[ ]` | 2.31–2.37 ms | −0.008、−0.005 ms（±0.010） | 2864／2848 KiB |
| `/bin/ls / \| grep -c .` | 3.87–4.01 ms | −0.006、+0.016 ms（±0.018） | 3008／3008 KiB |

執行檔從 4,709,248 位元組變成 4,676,464 位元組（量測時的建置）。

## 4. 登入與憑證

### 4.1 與原版共用

| | `gh` 2.72.0 | `glab` 1.106.0 |
|---|---|---|
| 設定 | `GH_CONFIG_DIR`、`$XDG_CONFIG_HOME/gh`、`~/.config/gh` 下的 `hosts.yml`、`config.yml` | `GLAB_CONFIG_DIR` 等位置下的 `config.yml`。完整查找順序由 [#141](https://github.com/chrischeng-c4/rush/issues/141) 對照原版確認 |
| 系統 keychain | service `gh:<host>`，account 為空字串（目前帳號）或使用者名稱（[config.go](https://github.com/cli/cli/blob/v2.72.0/internal/config/config.go)） | service `glab:<host>:<key>`，例如 `token`、`oauth2_refresh_token`；另有舊格式（[config_mapping.go 等](https://gitlab.com/gitlab-org/cli/-/tree/v1.106.0/internal/config)） |
| 讀取順序 | 環境變數、`hosts.yml` 明文、keychain | 由 `use_keyring` 等設定決定，順序由 [#141](https://github.com/chrischeng-c4/rush/issues/141) 確認 |

兩個原版都使用 [`zalando/go-keyring`](https://github.com/zalando/go-keyring)。它在 macOS 上執行 `/usr/bin/security`，寫入的值加上 `go-keyring-base64:` 前綴（`gh` 用 [v0.2.5](https://github.com/zalando/go-keyring/blob/v0.2.5/keyring_darwin.go)，`glab` 用 [v0.2.8](https://github.com/zalando/go-keyring/blob/v0.2.8/keyring_darwin.go)）。rush 必須能解這個格式（也要能解舊的 `go-keyring-encoded:`）。

keychain 的存取方式在 [#126](https://github.com/chrischeng-c4/rush/issues/126) 以暫存 keychain 實測後決定：項目由 `security` 建立，rush 用 Security.framework 直接讀取時可能跳出授權視窗（未查證）。無法回應視窗的呼叫不得卡住。

### 4.2 更新

- `gh` 的 OAuth token 與 `glab` 的 refresh token 流程各自比照原版。`glab` 的 refresh 會改寫儲存的 token，rush 與原版可能同時更新：寫入用原子改名，更新前重讀，失敗時不刪除既有憑證。
- daemon 的 token 快取只在記憶體。寫入磁碟或 keychain 只發生在登入、登出、切換與 OAuth 更新時，對象是與原版共用的憑證位置。這是[路線圖 D5](../roadmap.md#7-待使用者決定)「token 絕不寫入磁碟」的例外。
- 解不開或讀不懂的憑證保留原狀並報錯（與 024 的決定一致）。
- 寫 `hosts.yml`／`config.yml` 時保留不認識的欄位與註解。

### 4.3 不外洩

- token 與 secret 只送到它所屬的主機；重新導向到其他 origin 不帶憑證。
- 不寫入 stats、trace、debug log、錯誤訊息或命令形式記錄。只有使用者明確要求的指令（`auth token`、`--show-token`）輸出 token。
- 不跨主機、帳號或設定目錄快取。
- 不經命令列參數傳給子行程。
- 新檔案 0600、目錄 0700。
- 伺服器回傳的文字只在輸出到終端機時清理控制字元；非終端機的 stdout 必須與原版逐位元組相同。刻意與原版不同的地方列在第 10 節。

## 5. 寫入規則

- **最多一次。** 沿用 [daemon](../daemon.md#a-gh--glab-write-runs-at-most-once) 的規則：只有確定沒有送出時才能改走別的路徑。daemon 與原版都不重試。
- **結果不明。** exit 1，stderr 含 `rush: the write may already have happened; check the result before you retry`。用戶端行程執行的寫入用同一行。多步驟指令（例如合併後刪除分支、建立 release 後上傳檔案）要說明哪些步驟已完成。`glab` 的逾時訊息見 [#57](https://github.com/chrischeng-c4/rush/issues/57)。
- **確認流程。** 原版要求確認的指令（例如刪除類指令的 `--yes`、輸入名稱確認），rush 要求相同的輸入。非互動且沒有確認參數時，在送出前失敗。rush 不自動代替使用者確認。
- **guard。** 目前 guard 拒絕 `gh api` 與 `glab api` 的 `DELETE`。原生化不得讓 guard 的判斷變鬆：新增的刪除類指令在各自的 issue 寫明 guard 的處理與測試。判斷在送出任何請求前完成，alias 展開後也要判斷。
- **不重跑比對。** 與原版對照時，兩邊各對自己的假伺服器送一次。
- **決定與測試。** 維護者 2026-12-20 的整批決定取代[路線圖規則 11](../roadmap.md#4-每個內建命令與回退的規則) 的逐命令決定。測試依 [#122](https://github.com/chrischeng-c4/rush/issues/122) 共用驗收條件 7，只用本機假伺服器，不寫真實的 repo 或帳號。

## 6. 測試方法

### 6.1 覆蓋表

資料都在 [`tests/forge/`](../../tests/forge/)，一個指令群組（指令的第一個字）一個檔案：

| 目錄 | 內容 | 怎麼產生 |
|---|---|---|
| `help/<tool>/` | 固定版本原版的 `--help` 原文 | 產生器 |
| `supplement_<tool>.tsv` | `--help` 不顯示的項目（隱藏指令、隱藏與棄用參數、`glab` 的別名），各列註明原始碼檔案 | 對照版本 tag 的原始碼手寫，產生器向原版逐項確認 |
| `inventory/<tool>/` | 指令、別名、參數、help topic，含參數是否取值與預設值 | 產生器，不手改 |
| `status/<tool>/` | 原生與部分原生的項目，各指向一個比對案例。沒有列出的就是交給原版 | 手寫，由測試驗證 |

`tests/forge_coverage.rs` 在下列情況失敗：清單和 `help/` 與 `supplement` 重新推出的結果不同；`status/` 指向不存在的項目或案例；案例的參數沒有用到它宣稱的指令或參數；「原生」的項目不符合下面的條件。`tests/forge_compare.rs` 另外對每個宣稱原生形式的指令逐一試它的其他參數，rush 自己處理而覆蓋表沒有列出的參數也會失敗。

- **原生**：非終端機下，該參數由 rush 處理，用到它的案例都和原版相同，而且該指令至少有一個錯誤案例、錯誤案例也都相同。取值的參數（例如 `--json` 的欄位名、`--state` 的值、`--jq` 的運算式；清單中的 `value` 與可省略值的 `optional`）另外要有一個給它錯誤值的案例（案例的 `bad_value` 欄位指出是哪個參數，原版必須失敗），而且相同。「相同」的範圍見下段。
- **部分**：rush 只處理某些值或組合，或處理了但和原版有差異。
- **交給原版**：rush 不處理。
- 指令本身目前最多是「部分」，因為終端機輸出仍交給原版。

「相同」的範圍（維護者 2026-12-21 決定，[#122](https://github.com/chrischeng-c4/rush/issues/122) 共用驗收條件 1）：

- **讀取**：stdout、stderr（含錯誤訊息）、結束狀態和檔案變更相同。請求可以不同，例如原版用 GraphQL、rush 用 REST。
- **寫入**：上述之外，送出的寫入請求和順序也要相同；寫入前的讀取請求可以不同。`GET`、`HEAD` 和確定只含 query 操作的 GraphQL 是讀取，其他請求都是寫入；看不懂的 GraphQL 內文也算寫入（批次陣列、含 `\u` 跳脫、重複的 `query` 欄位、block string）。測試由請求內容判斷，不手動標記；原版只讀取而 rush 寫入，算請求不同。

依這個規則目前沒有「原生」的參數。成功案例已經相同的讀取參數，`gh` 有 `api --hostname`、`api --jq`、`issue`／`pr` 的 `view`、`list`、`checks`、`diff` 的多數參數；`glab` 只有 `api` 的 get 與 `--paginate`。`glab` 的 `mr`／`issue` 的 `view`、`list` 在 `-F json` 的輸出和原版不同。這些指令的錯誤訊息都和原版不同（rush 印 `gh: …` 或 `glab: …` 加 `(HTTP 404)`，原版印自己的錯誤訊息）。寫入案例裡，寫入請求和原版相同的只有幾個 `glab` 案例，而它們的 stdout 或 stderr 不同。

這些檢查的限制：

- CI 沒有固定版本的原版，只能確認 `inventory/` 和已提交的 `help/`、`supplement` 一致。`help/` 與 `supplement` 是否仍和原版一致，要在同時裝有 `gh` 2.72.0 與 `glab` 1.106.0 的機器上用 `FORGE_LIVE=1` 確認；缺任何一個，測試失敗。
- `FORGE_LIVE=1` 只能確認 `supplement` 列出的項目存在。`--help` 不顯示的 `glab` 別名是從原始碼手寫，漏列時沒有測試會發現。
- 參數是否取值（`value`／`bool`）由原版決定，說明文字看不出來。CI 只核對各工具的數量，擋下單獨改一項；要逐項確認用 `FORGE_LIVE=1`。
- 反向檢查每次只加一個參數，取值的參數只試 `tests/forge/run.rs` 裡固定的一組值。只接受其他值、或要和別的參數一起使用才由 rush 處理的參數，可能少列。

印出目前覆蓋率（不需要原版）：

```sh
cargo run --example forge_coverage
```

重新產生 `help/` 與 `inventory/`（需要 `gh` 2.72.0 與 `glab` 1.106.0，版本不符就停止）：

```sh
cargo run --example forge_coverage -- generate
```

### 6.2 與原版對照

- 案例定義在 [`tests/forge/cases/`](../../tests/forge/cases/)：參數、輸入檔案、假伺服器的回應、rush 的預期（相同、哪些欄位不同、或交給原版）。
- 假伺服器只聽 localhost（[`tests/common/mock.rs`](../../tests/common/mock.rs)，和其他 `gh`／`glab` 測試共用），記錄方法、路徑、標頭與內文。`HOME`、設定目錄是暫存目錄，token 是 `fake-token-not-real`，代理指向關閉的連接埠。
- 原版指到假伺服器的方法：`gh` 用設定 `http_unix_socket`（經 Unix socket 送出明文 HTTP，主機仍是 `api.github.com`）；`glab` 在 `config.yml` 對 `GITLAB_HOST` 設 `api_protocol: http`。rush 用 `RUSH_GH_API_BASE`、`RUSH_GLAB_API_BASE`。
- 比較 stdout、stderr、結束狀態、工作目錄與設定目錄的檔案和權限；請求只比較寫入請求的順序與內容（[6.1](#61-覆蓋表)）。C 與 en_US.UTF-8 各跑一次。案例可以指定 stdout 是終端機（PTY）。
- 請求依送出的順序記錄。原版同時送出多個請求時順序不固定，案例用 `order` 註明：`ReadsMixed` 只把相鄰的讀取排序，寫入的順序仍要相同（`pr checks`、`pr merge`，原版平行查詢功能支援）；`Mixed` 連寫入也排序，只用於原版平行送出寫入的案例（目前只有 `issue edit`，[editable_http.go](https://github.com/cli/cli/blob/v2.72.0/pkg/cmd/pr/shared/editable_http.go)）。
- 交給原版的案例，rush 不能先送出任何請求，原版要剛好執行一次、參數完全相同，rush 也要傳回它的結束狀態。反向檢查也確認沒有列在表上的參數，在交給原版前沒有送出請求。
- 不比較的部分：`HOME` 裡設定目錄以外的檔案（[#126](https://github.com/chrischeng-c4/rush/issues/126) 處理登入時再加）；連接埠與暫存目錄換成固定文字；JSON 內文忽略鍵的順序；標頭只比較 `Accept`、`Authorization` 的 token（不比 `token`／`Bearer` 寫法）、`Content-Type`（有內文時）、`Private-Token`、`X-GitHub-Api-Version` 和案例自己加的 `X-` 標頭。
- 原版的結果提交在 [`tests/forge/expected/`](../../tests/forge/expected/)。CI 沒有固定版本的原版，只用固定結果比對 rush。
- rush 的輸出或請求和原版固定結果不完全相同的案例（含只差讀取請求的），rush 目前的結果另外提交在 [`tests/forge/expected_rush/`](../../tests/forge/expected_rush/)。rush 的結果要和它完全相同，所以在已宣告有差異的欄位裡變得更糟也會失敗。改了 rush 的行為後用 `FORGE_RECORD_RUSH=1 cargo test --locked --test forge_compare` 重錄，並檢查 diff；修到某個欄位和原版相同時，案例列出的欄位也要跟著改。
- 原版或 rush 打到假伺服器沒有設定的路徑時，案例失敗。要測 404 就明確設定回 404 的路由。
- 重錄固定結果（會先檢查原版版本）：`FORGE_RECORD=1 cargo test --locked --test forge_compare`。確認固定結果、`help/` 與 `supplement` 仍和本機原版一致：`FORGE_LIVE=1 cargo test --locked --test forge_compare --test forge_coverage`。重錄後檢查 diff 不含本機路徑、使用者名稱或 token。
- 子程序的環境先清掉繼承的 `RUSH_*`（[#70](https://github.com/chrischeng-c4/rush/issues/70)）；原版另外清掉整個環境。
- TDD：每個 issue 先提交失敗的測試。

## 7. 成本上限

- 沒有使用 `gh`／`glab` 的呼叫，不增加可量測的啟動 CPU 與記憶體。`rush` 二進位不靜態連結新的系統函式庫；需要時才 `dlopen`。
- 每個指令群組合併前，比較 release 版與原版的 CPU（用戶端加 daemon），並以 `true` 等不相關命令比較改動前後的啟動 CPU。分開記錄 CPU time 與 wall time（[performance](../performance.md)）。
- 執行檔大小：每個 PR 記錄 release 版改動前後的位元組數（`cargo build --release` 後 `ls -l`），新增 crate 時另記它的部分。不設固定上限；單一 PR 增加超過 500 KiB 時說明原因（提議值，維護者可改）。
- 大型靜態表（說明文字等）放在唯讀資料段，不在啟動時解析或配置。

## 8. 相依關係與風險

順序與勾選狀態以 [#122](https://github.com/chrischeng-c4/rush/issues/122) 為準，本節只列相依關係和可以平行的組合。

```
#123 → #124 → #125 → gh 指令群組（#127–#139）→ #140
                   → #142 → glab 指令群組（#143–#149）→ #150
```

- #125 完成前，指令群組不開始。#130 依賴 #129；#137 依賴 #126；#143 起依賴 #142；#149 也依賴 #141。
- 依 3.1 切分且 #125 的登記機制完成後，可以平行的組合：#127、#128、#129、#131；#132–#136；#142 之後的 `glab` 各群組。需要新的登記能力時，先以獨立的小 PR 改共用層。#126 與其他會改 `forge/store.rs` 的項目不同時進行。

| Issue | 主要風險 |
|---|---|
| [#124](https://github.com/chrischeng-c4/rush/issues/124) | 說明文字漏掉隱藏參數；清單要和原始碼核對 |
| [#125](https://github.com/chrischeng-c4/rush/issues/125) | `gojq`、Go template、Markdown 與表格寬度很難逐字相同；重構破壞既有行為 |
| [#126](https://github.com/chrischeng-c4/rush/issues/126)、[#141](https://github.com/chrischeng-c4/rush/issues/141) | 弄壞使用者的登入；keychain 授權視窗；rush 的 OAuth app 尚未註冊 |
| [#127](https://github.com/chrischeng-c4/rush/issues/127)、[#142](https://github.com/chrischeng-c4/rush/issues/142) | 欄位語法與方法推斷；讀寫誤判 |
| [#128](https://github.com/chrischeng-c4/rush/issues/128)、[#144](https://github.com/chrischeng-c4/rush/issues/144) | 範本、project 等需要多個請求；部分成功 |
| [#129](https://github.com/chrischeng-c4/rush/issues/129) | `checkout` 中途失敗留下半完成的工作區 |
| [#130](https://github.com/chrischeng-c4/rush/issues/130)、[#143](https://github.com/chrischeng-c4/rush/issues/143) | 合併與刪分支無法復原；自動 push 與 fork |
| [#131](https://github.com/chrischeng-c4/rush/issues/131)、[#145](https://github.com/chrischeng-c4/rush/issues/145) | `watch` 與串流的間隔、中斷；log 很大 |
| [#132](https://github.com/chrischeng-c4/rush/issues/132)、[#133](https://github.com/chrischeng-c4/rush/issues/133)、[#146](https://github.com/chrischeng-c4/rush/issues/146) | 刪除類指令的 guard；大檔上傳下載、解壓路徑 |
| [#134](https://github.com/chrischeng-c4/rush/issues/134)、[#136](https://github.com/chrischeng-c4/rush/issues/136) | 搜尋語法與大量 GraphQL 分頁 |
| [#135](https://github.com/chrischeng-c4/rush/issues/135) | `secret set` 的加密（11.1） |
| [#137](https://github.com/chrischeng-c4/rush/issues/137) | 下載並執行第三方程式；extension 內再呼叫 `gh` |
| [#138](https://github.com/chrischeng-c4/rush/issues/138) | 通道協定沒有公開規格文件可依賴（未查證是否另有規格） |
| [#139](https://github.com/chrischeng-c4/rush/issues/139) | 驗證做錯會回報假的成功 |
| [#147](https://github.com/chrischeng-c4/rush/issues/147)、[#148](https://github.com/chrischeng-c4/rush/issues/148)、[#149](https://github.com/chrischeng-c4/rush/issues/149) | 使用量低，缺少真實案例；下載外部執行檔的驗證 |
| [#140](https://github.com/chrischeng-c4/rush/issues/140)、[#150](https://github.com/chrischeng-c4/rush/issues/150) | 沒有原版時任何缺口都會直接失敗 |

## 9. 授權

| 專案 | 授權 | 來源 |
|---|---|---|
| `gh` 2.72.0 | MIT，Copyright (c) 2019 GitHub Inc. | [LICENSE](https://github.com/cli/cli/blob/v2.72.0/LICENSE) |
| `glab` 1.106.0 | MIT，Copyright (c) 2022-present GitLab Inc.、Copyright (c) 2019 GitHub Inc. | [LICENSE](https://gitlab.com/gitlab-org/cli/-/blob/v1.106.0/LICENSE) |

rush 也是 MIT。`tests/forge/help/` 與 `tests/forge/expected/` 收錄原版的說明文字和輸出，兩份授權全文放在 [`tests/forge/LICENSES.md`](../../tests/forge/LICENSES.md)。移植程式、說明文字、訊息或測試資料時：在檔頭註明來源檔案、版本與原著作權行，並把兩份授權全文放進 repo（例如 `THIRD_PARTY_NOTICES`，由第一個移植的 PR 建立），隨原始碼與發行檔散布。原版相依函式庫（`gojq`、`go-gh` 等）的授權各不相同，移植它們的內容前逐一查證。名稱與商標的使用限制未查證。

## 10. 刻意的差異

所有與原版不同的行為和不固定的欄位，由各 issue 記在本節；做不到逐字相符的項目交維護者決定。目前已有：

- 取不到確認結果的寫入回報失敗（[daemon](../daemon.md#a-write-is-successful-only-when-the-reply-confirms-it)）。
- 結果不明的寫入多一行提示（第 5 節）。
- `gh pr merge --auto` 對可以立即合併、已合併或使用 merge queue 的 PR，行為與原版不同（[daemon](../daemon.md#a-write-is-successful-only-when-the-reply-confirms-it)）。由 [#130](https://github.com/chrischeng-c4/rush/issues/130) 處理。

## 11. 決定與待決定事項

維護者 2026-12-20 決定了 11.1(a)、11.2 和 11.4；11.3 維持建議；11.1(b)、(c) 研究後再決定。未決定的項目不影響 #124、#125 和常用的 `gh` 指令群組（#127–#131）。各節保留選項與理由。

### 11.1 是否新增 crate

現況：相依只有 `libc` 和 macOS 上的 `ring`（為 `gws` 加入）。不自行實作密碼學。

**(a) `gh secret set`。** GitHub 要求用 libsodium 加密（[文件](https://docs.github.com/en/rest/guides/encrypting-secrets-for-the-rest-api)）；sealed box 是 X25519、XSalsa20-Poly1305，nonce 由 BLAKE2b 導出（[libsodium](https://libsodium.gitbook.io/doc/public-key_cryptography/sealed_boxes)）。

- `ring` 0.17.14 有 X25519（`agreement`），AEAD 只有 AES-GCM 與 ChaCha20-Poly1305，原始碼中沒有 XSalsa20 或 BLAKE2b。不夠。
- macOS [CryptoKit](https://developer.apple.com/documentation/cryptokit) 列有 Curve25519、ChaChaPoly、AES，沒有 XSalsa20 或 NaCl box；SDK 的 CommonCrypto 與 Security 標頭也沒找到。CryptoKit 只有 Swift 介面。不夠。

| 選項 | 影響 |
|---|---|
| A. 加 RustCrypto [`crypto_box`](https://crates.io/crates/crypto_box)（`seal` 功能） | 純 Rust，帶入數個相依；審查狀態在加入前確認 |
| B. 執行時 `dlopen` 系統上的 libsodium | 不加 crate，但 macOS 沒有內建，使用者要自己安裝，不符合開箱即用 |
| C. `secret set` 維持交給原版 | 達不到 100% |

**已決定（維護者，2026-12-20）：A。** 同意加入 `crypto_box`，只用於 `gh secret set`，只在 macOS。加入前確認它的審查狀態、授權和對執行檔大小的影響（[#135](https://github.com/chrischeng-c4/rush/issues/135)）。

**(b) `gh attestation verify`。** 原版用 [`sigstore-go`](https://github.com/sigstore/sigstore-go)，涵蓋憑證鏈、簽章、透明度記錄、時間戳與 TUF 信任根。

| 選項 | 影響 |
|---|---|
| A. 用 [`sigstore`](https://crates.io/crates/sigstore)（sigstore-rs） | 相依很多、執行檔明顯變大；功能與原版的政策檢查是否對等未查證 |
| B. 用 `ring`、`rustls-webpki` 類 crate 或 Security.framework 做基本驗證，rush 組合 bundle、TUF 與政策流程 | 相依少；驗證流程自己寫，做錯就是假的成功 |
| C. 驗證時啟動外部 `cosign`（原版不這樣做） | 使用者要另裝，輸出無法相同 |

**待決定（研究後）。** 建議：#139 排在 `gh` 最後，開始前先做比較（功能缺口、相依、大小）再定 A 或 B。不建議 C。

**(c) codespace 通道。** 原版用 [microsoft/dev-tunnels](https://github.com/microsoft/dev-tunnels) 的 Go SDK 經中繼服務做連接埠轉送，之上有 SSH 層和 gRPC（[portforwarder](https://github.com/cli/cli/tree/v2.72.0/internal/codespaces/portforwarder)、[rpc](https://github.com/cli/cli/tree/v2.72.0/internal/codespaces/rpc)）；最後的 shell 用系統 `ssh`／`scp`。

同一個 repo 有官方的 [Rust SDK（`rs/`）](https://github.com/microsoft/dev-tunnels/tree/main/rs)，`connections` feature 支援管理 API 和用戶端、主機端連線；[功能表](https://github.com/microsoft/dev-tunnels#feature-matrix)列出它沒有重新連線、access token 自動更新和 SSH keep-alive。它依賴 `tokio`、`reqwest`、`hyper`、`tokio-tungstenite`，SSH 子 crate 建在 OpenSSL 上且不發布到 crates.io（[Cargo.toml](https://github.com/microsoft/dev-tunnels/blob/main/rs/ssh/Cargo.toml)）。crates.io 上的 [`tunnels`](https://crates.io/crates/tunnels) 是 0.1.0（2024-03），沒有標 repository，是否為官方發行未查證。

| 選項 | 影響 |
|---|---|
| A. 以固定 commit 的 git 相依使用官方 Rust SDK | 不用自己實作通道協定；帶入 async runtime 與 OpenSSL（macOS 沒有可用的系統版本，需要 vendored），執行檔與建置時間增加；缺的功能要自己補 |
| B. 另外發行一個輔助執行檔承擔通道 | 主執行檔不變大；多一個要安裝與更新的檔案 |
| C. 通道類指令維持交給原版 | 達不到 100% |

**待決定（研究後）。** 建議：#138 先做只用 API 的指令。通道部分先量 A 的大小與相依，並確認中繼連線與 `gh` 相容；可接受就用 A 並放進 B 的獨立輔助執行檔，避免主執行檔帶入這些相依。

### 11.2 瀏覽器登入的 OAuth client

- `gh` 把自己的 client ID 與 client secret 寫在原始碼（[flow.go](https://github.com/cli/cli/blob/v2.72.0/internal/authflow/flow.go)）。
- `glab` 對 gitlab.com 使用內建的 client ID（[host.go](https://gitlab.com/gitlab-org/cli/-/blob/v1.106.0/internal/glinstance/host.go)），不需要 secret；自架主機要使用者設定 `client_id`（[文件](https://docs.gitlab.com/cli/auth/login/)）。
- GitHub 文件說 CLI 這類公開用戶端無法保護 secret，而且任何人都能拿 client ID 來登入（[best practices](https://docs.github.com/en/apps/oauth-apps/building-oauth-apps/best-practices-for-creating-an-oauth-app)）。第三方工具沿用另一個應用程式的 client 是否符合服務條款：**不確定**。在 [服務條款](https://docs.github.com/en/site-policy/github-terms/github-terms-of-service)讀到的部分沒有找到相關文字（沒有讀完全文），GitLab 的條款未查證。技術上可行不代表允許；授權畫面會顯示成 GitHub CLI 或 GitLab CLI，使用者看不出是 rush，原廠也可以隨時撤換。

| 選項 | 影響 |
|---|---|
| A. 沿用原版的 client | 行為與 scope 最接近原版；條款不確定 |
| B. 維護者註冊 rush 自己的 OAuth app | 授權畫面顯示 rush；要維護 app；GitHub 組織可能需要另外核准，既有的組織核准不沿用 |
| C. 只支援 `--with-token` 與讀取原版既有登入 | 沒有瀏覽器登入，達不到 100% |

**已決定（維護者，2026-12-20）：B。** 註冊 rush 自己的 OAuth app，GitHub 與 gitlab.com 各一個；使用者仍可設定自己的 `client_id`。註冊由維護者進行，[#126](https://github.com/chrischeng-c4/rush/issues/126)、[#141](https://github.com/chrischeng-c4/rush/issues/141) 開始時提出需要的設定。註冊完成前可以先做：讀取與寫出共用憑證、`--with-token`、`status`、`logout`、`switch`、`token`、`setup-git`，以及用可替換的 client 對假 OAuth 服務寫完登入流程。

### 11.3 對照版本的更新時機

| 選項 | 影響 |
|---|---|
| A. 固定到 #140／#150 完成，之後才升版 | 目標不移動；新版的指令暫時交給原版或回報錯誤 |
| B. 每季升版 | 較新；覆蓋表與 fixture 持續變動，可能一直做不完 |
| C. 使用紀錄出現新版功能時才升 | 工作量最小；落後程度不固定 |

沒有另外決定。epic [#122](https://github.com/chrischeng-c4/rush/issues/122) 已固定版本，維持建議 A（2026-12-20）；例外是影響安全或服務端 API 停用的變更，單獨開 issue 處理。#140 之後依 C，另外每半年檢查一次原版的變更紀錄。

### 11.4 「100%」的平台範圍

現有的 daemon 端 `gh`／`glab` 程式只支援 macOS；keychain 與 crate 的設計也以 macOS 為前提。

| 選項 | 影響 |
|---|---|
| A. 以 macOS 為準，Linux 維持交給原版 | 範圍明確；Linux 上仍需要安裝原版 |
| B. macOS 與 Linux 都算 | 要另做 Linux 的 daemon、keyring、TLS 與 CI 測試；時程明顯拉長 |

**已決定（維護者，2026-12-20）：A。** 100% 以 macOS 為準，Linux 維持交給原版，需要時另開 issue。
