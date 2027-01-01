# 041 內建 CLI 各自一個 crate

狀態：設計，還沒搬移。Epic：[#398](https://github.com/chrischeng-c4/rush/issues/398)，本文件：[#399](https://github.com/chrischeng-c4/rush/issues/399)。

## 1. 決定

維護者 2027-01-01 同意：內建的 `git`、`gh`、`glab`、`gcloud`、`gws` 各自拆成一個 crate，**留在同一個 repo**，由 `rush` 引用，仍編譯成一個執行檔。在 gcloud 階段 1（[#393](https://github.com/chrischeng-c4/rush/issues/393)）合併後、階段 2 之前開始。

### 目標

- 多個 agent 可以同時改不同的 CLI，少改到同一批檔案。
- 改一個 CLI 時，可以只編譯和測試它。
- 依賴方向由編譯器和自動檢查保證，不靠約定。
- 保留日後單獨發行，或搬成獨立 repo 的可能。

### 不做

- 不拆成獨立 repo。共用程式還在變動，分開後一次改動要跨 repo 更新版本；guard 也要和 CLI 在同一次改動裡更新。
- 不提供單獨的執行檔，不發布到 crates.io（`publish = false`）。
- 不順便改功能。

## 2. 現況

以 main `6eb9873` 計算，`git ls-files 'src/*.rs' | xargs wc -l` 共約 13.4 萬行，含程式內的單元測試。

| 部分 | 行數（約） |
|---|---:|
| `git` | 19,500 |
| `gh`、`glab` | 9,200 |
| `gcloud` | 5,500 |
| `google`（gws、kubectl、kustomize、Storage 與共用的 Google 程式） | 18,400 |

全部是同一個 crate，所以任何模組都能引用任何模組。拆分前要解開以下引用：

| 引用 | 位置 | 為什麼擋住拆分 |
|---|---|---|
| `signal` → `git::remove_held_locks` | `src/signal.rs` | 底層引用 CLI |
| `curl_ffi` → `google::http::loopback`，以及 `list_log_entries` 的 Google 位址與規則 | `src/curl_ffi.rs` | 底層含 CLI 的規則 |
| `jq` → `agent::input_fd`、`tools` | `src/jq.rs` | `gh --jq` 需要 `jq`，但它引用 shell 的部分 |
| `git`、`google` → `tools`（雜湊、Base64、檔名）、`fs_tools` | `src/git`、`src/google` | `tools` 引用 shell 和大部分內建工具 |
| 各 CLI → `shell::Var`、`shell::Shell` | 全部 | CLI 引用 shell |
| `gh` → `shell::forge_original` | `src/gh.rs` | CLI 引用 shell |
| `glab` → `gh`（登入程式、快取、時間） | `src/glab.rs` | CLI 互相引用 |
| `google` → `gcloud`（JSON 輸出、錯誤格式） | `src/google.rs`、`src/google/` | 和 `gcloud` → `google` 形成循環 |
| `gcloud` → `editor::char_width` | `src/gcloud/output` | CLI 引用 REPL |
| `google` 分派 gcloud、gsutil、gws、kubectl | `src/google.rs` | 共用層引用下游的 CLI |
| GKE 取證 → `gcloud::token`（[#397](https://github.com/chrischeng-c4/rush/pull/397) 加入） | `src/google/credentials.rs` | kubectl 會引用 gcloud |
| `ipc` 讀取編譯時的版本、提交與 build ID，並載入 `history_cli.rs` | `src/ipc.rs` | 根目錄 `build.rs` 設定的變數只給 `rush` 套件 |
| 單元測試直接建立 `Shell` | `src/git/config.rs` | 測試不能原封不動搬走 |

## 3. 結構

```text
Cargo.toml            workspace，也是 rush 套件
src/                  rush：shell、agent 路由、guard、daemon、REPL、文字工具
crates/
  rush-cli-core/      共用的底層
  rush-git/
  rush-gh/
  rush-glab/
  rush-google/        Google 的登入、HTTP、輸出與錯誤格式
  rush-gcloud/        gcloud 與 gsutil
  rush-gws/
  rush-kube/          kubectl 與 kustomize
```

依賴只有一個方向：

```text
rush ─→ 各 CLI ─→ rush-google（只有 Google 的工具）─→ rush-cli-core
```

- CLI 不引用 `rush`，也不引用另一個 CLI。Cargo 只禁止循環，**仍允許一個 CLI 單向引用另一個**。所以步驟 2 加入一項測試，用 `cargo metadata` 取得 workspace 成員的依賴，和允許清單比對，多一條就失敗。
- `rush-kube` 不在維護者列出的五個 CLI 內，但程式現在和 `google` 放在一起，照「一個 CLI 一個 crate」分出來。GKE 的憑證取自 `rush-google`，不引用 `rush-gcloud`。
- `lighthouse` 也可以用同樣方式拆，不在這次範圍。

### `rush-cli-core` 的內容

- `sys`、`raw`、`ipc` 的 JSON 與 RPC、`curl_ffi` 的通用部分、`zlib_ffi`、`signal`、`pattern`、`regex`。它們之間的引用都在同一個 crate 內，不會形成 crate 循環
- 從 `tools` 拆出的雜湊、Base64 與檔名函式、從 `fs_tools` 拆出的不覆寫搬移、從 `editor` 拆出的字元寬度
- `jq` 的引擎。讀取 shell 輸入的部分留在 `rush`
- 新的環境介面（見下）

**不放進 core：** 版本、提交與 build ID 的組裝、遙測和 `history_cli.rs` 留在 `rush`，需要時由 `rush` 傳入。core 和 CLI 不使用 `RUSH_SHA`、`RUSH_BUILD_ID`、`RUSH_DIRTY`。

放進來的條件：至少兩個 crate 使用，而且不含任何 CLI 或 shell 的規則。只有一個 CLI 用的程式留在該 CLI。

### `rush-google` 的內容

- Google 的 HTTP、允許的主機、記錄讀取、JSON 與 YAML 輸出、錯誤格式、Storage 的共用部分
- 憑證儲存與 token：CLI 帳號和 ADC 的讀取、更新與快取。`rush-gcloud` 的 `auth` 指令和 `rush-kube` 的 GKE 取證都使用它，兩套身分仍依 [040 第 4.2 節](040-gcloud-native.md#42-登入方式)隔離
- 設定檔的讀取。寫入設定與登入流程留在 `rush-gcloud`

**分派留在 `rush`。** 判斷命令屬於哪個 CLI、標準安裝路徑、串流輸出和遙測分類，都不搬進 `rush-google`。步驟 3 時 `gws` 還在 `rush` 裡，它直接引用新的 `rush-google`，不保留第二份。

### `gh` 與 `glab` 的共用部分

登入程式的尋找、檔案時間戳與 token 快取移到 core 的一個模組，內容不含任何一家的主機或規則。`forge_original` 改由 `rush` 算好後傳入。

### `rush` 與 CLI 的介面

每個 CLI 對外的基本介面：

| 介面 | 用途 | 限制 |
|---|---|---|
| `classify(argv)` | agent 路由與覆蓋率判斷能否原生執行 | 不讀檔、不連網、不讀憑證 |
| `run(argv, env)` | 在 shell 行程執行 | 回傳輸出與狀態，或「未執行，可以交給原版」 |
| `handle(request)` | 在 daemon 執行讀取 | 只給有 daemon 路徑的 CLI |

另外需要的接點，逐一列出，其餘不公開：

| 接點 | 現在的位置 | 作法 |
|---|---|---|
| `git` 的命令替換判斷與交給原版的記錄 | `src/shell.rs`、`src/form.rs` | `rush-git` 公開判斷函式；記錄由 `rush` 的轉接程式送出 |
| 是否串流輸出 | `src/expand.rs`、`src/shell.rs` | 留在 `rush` 的分派，向 CLI 查詢參數 |
| daemon 的 token 快取型別 | `src/daemon.rs` | 型別由 `rush-google` 定義，daemon 只持有，不讀內容 |
| 中斷時移除鎖定檔 | `src/signal.rs` | 見下方「訊號」 |

- **環境。** 現在傳的是 `HashMap<String, Var>` 加上暫時的變數。改由 core 定義唯讀的 `Env` 介面（查一個變數、列出已匯出的變數），由 `rush` 為自己的變數實作。不複製整份環境，避免每次呼叫多花時間。
- **訊號。** core 提供一個登記清理函式的位置，`git` 登記移除鎖定檔的函式。清理在訊號處理中執行，所以只能用原子操作讀取函式指標，不配置記憶體、不取得鎖。
- **guard 留在 `rush`。** 它在執行前檢查完整的 shell 命令。新增刪除或寫入的指令時，CLI 與 guard 必須在同一個 PR 修改，這也是不拆 repo 的主要原因。

## 4. 編譯與相依套件

- 根目錄的 `Cargo.toml` 同時是 workspace 和 `rush` 套件，`src/main.rs`、`tests/` 和安裝方式不變。
- 版本、edition、授權和 lint 由 workspace 統一設定。各 crate 和 `rush` 使用同一個版本號。
- `build.rs` 留在根目錄。`rerun-if-changed` 要加入 `crates/`，否則只改成員時可能沿用舊的 build ID 與 dirty 標記。
- 共用一份 `Cargo.lock`。`ring` 只由需要它的 crate 引用，且維持只有 macOS。不新增外部 crate，所以不觸及[路線圖](../roadmap.md)第 4 節規則 6。
- **授權清單。** `tests/licenses.rs` 現在只把 `rush` 當成自己的套件，新的成員會被當成漏列的第三方。步驟 2 改成以 workspace 成員判斷，外部套件的核對不變。
- **Rusterm 的打包。** 它從根目錄執行 `cargo build --locked` 並取用 `release/rush`，再檢查提交、版本、dirty 與協定版本。根套件和執行檔名稱不變，所以入口不變；每一步仍要驗收。
- release 維持 `lto = true` 與 `codegen-units = 1`，跨 crate 仍可內嵌。執行檔大小與啟動成本仍以實測為準。

## 5. 測試與 CI

- **各 crate 的單元測試跟著程式搬。**
- **整合測試先留在根目錄的 `tests/`。** 它們啟動 `rush` 執行檔，Cargo 只把 `CARGO_BIN_EXE_rush` 提供給 `rush` 套件自己的整合測試。
- **CI 一定要改成 `cargo test --workspace`。** 根目錄是套件時，`cargo test` 預設只測 `rush`，搬走的單元測試會在沒有失敗訊息的情況下不再執行。建立 workspace 的同一個 PR 就要改，`AGENTS.md` 裡的命令也一起改。Linux 的 `cargo build --all-targets` 也要加 `--workspace`；clippy 已經有。不設定 `default-members`。
- **`scripts/ci/reuse.sh`** 只把根目錄的 `Cargo.toml` 當成快取條件，要加入各成員的 `Cargo.toml`，並更新 `tests/ci_gate.rs`。
- **每一步都比對測試清單。** 用 `cargo test --workspace -- --list` 比對搬移前後的名稱，只允許模組路徑改變，總數不得減少。
- **用到原始碼路徑的測試要更新。** 例如以 `CARGO_MANIFEST_DIR` 組出 `src` 的程式，以及檢查原始碼的測試；檢查範圍要涵蓋 `crates/`，不能因為搬走就少檢查。已知的有 `tests/licenses.rs` 的掃描與固定路徑、`third_party/ported/*/ORIGIN`、`THIRD_PARTY_NOTICES`、`scripts/gws-writes-index.py`。
- **需要 `Shell` 的單元測試**改用環境介面；做不到的移到根目錄，不刪除。
- **合併前的 CI 仍執行全部測試。** 只測受影響的 crate 可以用在本機開發。是否用在 CI，等拆分完成、量過時間後再由維護者決定。

## 6. 步驟

每一步是獨立的 PR，main 隨時可以發行。搬移檔案和修改程式分開提交，方便審查。

| 步驟 | 內容 | 完成條件（另加第 7 節） |
|---|---|---|
| 1 | 在原地解開第 2 節的引用，不搬檔案 | 第 2 節的引用都消失，並有測試防止再次加入 |
| 2 | 建立 workspace 與 `rush-cli-core`；更新 CI、`build.rs`、授權測試；加入依賴方向的測試 | 測試清單一致；故意加入不允許的依賴時測試會失敗 |
| 3 | `rush-google`、`rush-gcloud`、`rush-kube` | 從登入到讀取、GKE 取證、Storage 的測試通過；`gws` 在 `rush` 內仍正常 |
| 4 | `rush-gws` | 產生檔的腳本與授權路徑更新，重新產生的結果相同；登入與加密憑證的測試通過 |
| 5 | `rush-gh`、`rush-glab` | 共用的登入快取在兩邊各自隔離，切換帳號與登出後失效的測試通過 |
| 6 | `rush-git` | 中斷後移除鎖定檔、命令替換、交給原版的測試通過；官方測試套件的結果相同 |

`gcloud` 最先搬，因為接下來成長最多。`git` 最後，因為它和 shell 的接點最多，也最大。

步驟 1 在 gcloud 階段 1 的 PR 合併後才開始，否則會和它們大量衝突。

### 進行中的分支

`gws` 的草稿 [#387](https://github.com/chrischeng-c4/rush/pull/387)、[#388](https://github.com/chrischeng-c4/rush/pull/388)、[#389](https://github.com/chrischeng-c4/rush/pull/389) 與 `gh`／`glab` 的草稿 [#224](https://github.com/chrischeng-c4/rush/pull/224) 都會受影響。Git 通常能辨認搬移的檔案，但不保證沒有衝突。步驟 4、5 開始前，先由維護者決定要先合併、搬移後再更新，或關閉。

## 7. 每一步的驗收

1. 所有既有測試通過，測試清單符合第 5 節。
2. 純搬移的提交只有路徑與引用改變。
3. 用同一台電腦、同一個 toolchain 的 release 版，與前一步比較：
   - 執行檔大小
   - `rush -c true` 與一個 agent 呼叫的 CPU 時間
   - 改動一個 CLI 後重新編譯的時間
4. 前兩項沒有超出量測誤差的增加。超出時先找原因，不合併。
5. guard 的測試全部通過，沒有放寬。
6. 在乾淨的 checkout 執行 `cargo build --release --locked --bin rush`，`rush --version --json` 的提交、版本、dirty 與協定版本正確，`rush --licenses` 完整。
7. 步驟 2 和最後一步另外用 Rusterm 的打包流程驗收一次，只建置，不安裝。

步驟 1 開始前先量一次現況當基準，結果寫在本文件。

## 8. 風險

| 風險 | 處理 |
|---|---|
| 搬走的測試沒有執行，卻顯示通過 | CI 改用 `--workspace`，並比對測試清單 |
| 一個 CLI 引用另一個，編譯器不會擋 | 依賴方向的測試 |
| 原本的 `pub(crate)` 變成 `pub`，介面變大 | 只公開第 3 節的介面，其餘維持私有 |
| `rush-cli-core` 變成什麼都放的地方 | 第 3 節的放入條件，審查時檢查 |
| 環境介面讓每次呼叫變慢 | 唯讀介面、不複製，第 7 節實測 |
| 訊號處理時執行不安全的操作 | 清理函式的限制寫在 core，並保留中斷後移除鎖定檔的測試 |

## 9. 待決定

- 拆分完成後，CI 是否只測受影響的 crate。
- 是否提供單獨的執行檔，以及哪些 CLI 先提供。
- 草稿 PR（第 6 節）的處理。
- 拆分是否要在 0.10.0 發行前完成。步驟之間都可以發行，所以不影響發行日期。
