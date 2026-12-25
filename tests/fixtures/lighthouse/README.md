# Lighthouse 比對用的固定資料

規格：[027-lighthouse-native.md](../../../docs/issues/027-lighthouse-native.md) 第 10 節。項目 [#169](https://github.com/chrischeng-c4/rush/issues/169)。
對照版本固定為 Lighthouse 13.9.1 與 Chrome 159.0.8154.110。

## 內容

| 路徑 | 內容 |
|---|---|
| `coverage.tsv` | 覆蓋表：`種類`、`名稱`、`負責的 sub-issue`。種類是 `flag`、`audit`、`artifact` |
| `pages/` | 固定的測試頁面。大圖由本機伺服器在執行時產生，不放進 repo |
| `official/inventory.json` | 從官方套件取出的旗標、audit、artifact 清單 |
| `official/cli/` | `--help`（80 欄）、`--version`、`--list-*` 與參數錯誤的輸出和結束狀態 |
| `official/cli/cases.json` | 官方如何讀各種命令列：錯誤訊息，或解析出的設定、類別與 audit 數。由 `scripts/lighthouse-cli-cases.mjs` 錄製 |
| `official/cli/chrome-flags.json` | 官方把 `--chrome-flags` 的值拆成哪些 Chrome 參數（含 `cli/bin.js` 加的 `--enable-features`）。同一個腳本加 `--chrome-flags` 時只錄這個檔 |
| `official/cli/help-pipe.txt` | `--help` 輸出到管線時的內容 |
| `cli-cases/` | 上述命令列用到的設定檔、旗標檔、標頭檔與 URL 清單 |
| `unit-cases/` | 官方的訊息格式（`messages.json`）、根網域與第三方分類（`domains.json`），以及 Node 的 URL 解析（`urls.json`）；單項 audit 對假的 artifacts 的結果（`audits.json`）與 Node 的 `Date.parse`（`dates.json`）；`http-link-header` 如何讀 `Link` 標頭（`links.json`） |
| `official/seo/` | SEO 9 項的完整報告：官方 `-A` 讀 `official/runs/` 的 artifacts，JSON 與 CSV，英文與繁體中文。`changed` 是改過的 `full`：有框架、出錯與缺少的 artifacts、關閉截圖。由 `scripts/lighthouse-audit-cases.mjs` 錄製；本次執行的錯誤堆疊只留第一行，因為其他行是本機路徑 |
| `official/navigation/` | 官方載入頁面並只跑 SEO 9 項的完整報告、結束狀態與 stderr，22 種情況。情況與旗標見 `scripts/lighthouse-fixtures.py` 的 `NAVIGATIONS`。截圖內容與耗時不存 |
| `official/gatherers/<名稱>/` | 上面的情境看不出來的 artifacts：`gatherers`（圖片、表單、frame、主控台訊息、樣式）與 `clobber`（一個 gatherer 失敗）。只有官方 `-G` 的 `artifacts.json` 與 `run.json`，由 `record-gatherers` 錄製 |
| `official/runs/<情境>/` | `artifacts/`（官方 `-G`）、`report.json.gz`（官方 `-A` 讀同一份 artifacts）、`run.json`（旗標、結束狀態） |

`.gz` 檔是固定時間戳的 gzip。測試用 `/usr/bin/gzip -dc` 解壓。

固定資料約 2.2 MB（壓縮後的 trace、LHR 與一份 HTML 報告）。官方寫進檔案的兩種本機路徑在錄製時取代：Chrome 暫存設定檔（trace）與套件安裝目錄（錯誤堆疊，改成 `lighthouse:`）。其他本機路徑會讓錄製失敗。trace 另含錄製機器的硬體型號、系統與 GPU 版本，這些不是個人資料。

覆蓋表的旗標不另列 `--no-*`：負向旗標和它的正向旗標由同一個 sub-issue 負責。audit 有 167 個，比預設設定多 4 個，名稱見規格附錄 A。

## 命令列案例

`LIGHTHOUSE_DIR=<prefix>/node_modules/lighthouse node scripts/lighthouse-cli-cases.mjs` 重錄。它只呼叫官方的 `getFlags` 與 `initializeConfig`，不啟動 Chrome。

`cases.json` **不**涵蓋 `cli/bin.js` 與 `cli/run.js` 才做的事：讀 `--precomputed-lantern-data-path`（檔案不存在時官方報錯，案例記成 run）、`--port` 與 `--hostname` 的連線，以及錯誤的 stderr 格式。`--chrome-flags` 的拆解另見 `chrome-flags.json`。

## 單元案例與內嵌資料

```
LIGHTHOUSE_DIR=<prefix>/node_modules/lighthouse node scripts/lighthouse-unit-cases.mjs
LIGHTHOUSE_DIR=<prefix>/node_modules/lighthouse node scripts/lighthouse-audit-cases.mjs
LIGHTHOUSE_DIR=<prefix>/node_modules/lighthouse node scripts/lighthouse-link-cases.mjs
LIGHTHOUSE_DIR=<prefix>/node_modules/lighthouse python3 scripts/lighthouse-data.py
```

第一個重錄 `messages.json`、`domains.json` 與 `urls.json`。加 `--random=<資料夾>` 時改寫到該資料夾：4 萬個隨機 URL，以及全部已知的網域；再用 `LIGHTHOUSE_UNIT_CASES=<資料夾> cargo test --bin rush lighthouse::` 比對。改動 `src/lighthouse/url.rs` 或 `domains.rs` 時跑一次。`SEED=<數字>` 換一組。

第二個重錄 `audits.json`、`dates.json` 與 `official/seo/`。加 `--random=<資料夾>` 時改寫 5 萬多份隨機 artifacts 與 6 萬個日期到該資料夾，用 `LIGHTHOUSE_UNIT_CASES=<資料夾> cargo test --bin rush -- dates_are_those results_are_those` 比對。改動 `audits.rs`、`network.rs`、`robots.rs` 或 `date.rs` 時跑一次。

第三個重錄 `links.json`。加 `--random=<資料夾>` 時改寫 10 萬個隨機標頭，用 `LIGHTHOUSE_UNIT_CASES=<資料夾> cargo test --bin rush link_header` 比對。改動 `link_header.rs` 時跑一次。

第四個產生 `src/lighthouse/data/*.z` 與 `sources.tsv`。

## 情境

| 情境 | 涵蓋（規格第 10 節） |
|---|---|
| `full` | render-blocking CSS／JS、長任務、版面位移、大圖、無障礙錯誤、SEO 缺項、iframe |
| `devtools` | `full` 的頁面，`--throttling-method=devtools --preset=desktop` |
| `good` | 通過的對照頁 |
| `redirect` | 302 重導 |
| `notfound` | HTTP 404（`runtimeError`，exit 1） |
| `insecure` | HTTPS 以外：以 `--host-resolver-rules` 把 `insecure.test` 指到本機 |

## 檢查（CI，不需要 Node 與 Chrome）

```
python3 scripts/lighthouse-fixtures.py verify
cargo test --locked --test lighthouse_fixtures
```

`verify` 檢查：

- 覆蓋表和 `inventory.json` 完全一致，每一項都有負責者（#170–#183）。
- `inventory.json` 的旗標、audit 和 `official/cli/` 的 `help.txt`、`list-all-audits.json` 一致。
- 固定資料不含本機路徑、email 位址與常見格式的 token。
- 每個情境的官方結果確實包含上表的情況。

錄製者的使用者名稱和主機名稱只有錄製的機器知道，所以由 `record` 檢查。要在本機重查，執行 `verify privacy --local-names`。

## 比對

- A 層（同一份 artifacts）：`python3 scripts/lighthouse-fixtures.py compare <官方.json> <rush.json>`。比分數、`scoreDisplayMode`、`numericValue`（相對誤差 ≤0.1%）、`details`、`displayValue`、類別分數、`runtimeError`、`runWarnings` 與 `configSettings`（不比 `output`、輸入輸出與 Lantern 資料的路徑）。忽略時間戳與耗時。可讀 `.gz`。加 `--only-audits=<清單>` 時只比這些 audit，不比類別分數（規格第 10 節）。
- 載入頁面：`cargo test --locked --test lighthouse_navigation` 用本機的 Chrome（headless）執行 rush，和 `official/navigation/` 比整份報告。沒有 Chrome 時略過。單獨比一次的結果用 `compare-navigation`。
- 不需 trace 的 artifacts：`cargo test --locked --test lighthouse_navigation` 另用 debug 版的測試開關（規格第 7.5 節）收集全部，和 `official/runs/`、`official/gatherers/` 比。單獨比一次用 `compare-artifacts`；`artifacts` 列出比哪些、不比哪些。
- B 層（端到端）：`python3 scripts/lighthouse-fixtures.py e2e --candidate <命令>`。雙方交錯各跑 5 次，比中位數，容許誤差照規格第 10 節。需要下面的重錄環境。要在閒置的機器上跑：負載高時，官方版和自己比也會超出 TBT 的容許值。

## 重錄

只在維護者決定更換對照版本，或固定頁面改變時重錄。

1. 安裝官方套件到暫存目錄，不做全域安裝：

   ```
   npm install --prefix /tmp/rush-lh/prefix --cache /tmp/rush-lh/cache lighthouse@13.9.1
   ```

2. 準備 Chrome 159.0.8154.110。安裝的 Chrome 版本不同時，用 `CHROME_PATH` 指到同版本的 Chrome for Testing。
3. 執行：

   ```
   LIGHTHOUSE=/tmp/rush-lh/prefix/node_modules/.bin/lighthouse python3 scripts/lighthouse-fixtures.py record
   ```

`official/navigation/` 用 `record-navigations`（後面可加名稱，只錄那幾個）。每種情況錄兩次，不同就失敗。錄製與測試時，伺服器會在頁面加上固定的字型（`FONT`），否則元素的位置會隨機器的預設字型改變。

`official/gatherers/` 用 `record-gatherers`（後面可加名稱）。它加一個用到 `IFrameElements` 的官方 audit，否則官方不收集這個 artifact。

腳本先檢查兩個版本，不符就停止。啟動 Chrome 的每一條命令都要帶 `--chrome-flags=--headless`，沒有就在啟動前失敗。
執行時 `HOME` 與工作目錄是暫存目錄，Chrome 用 `chrome-launcher` 的暫存設定檔，頁面只由本機伺服器提供（port 8317）。

## 授權

`official/` 下的內容是 Lighthouse 的輸出，含其中的文字與程式產生的資料。聲明見 [NOTICE.md](NOTICE.md)，授權全文見 [LICENSE.lighthouse](LICENSE.lighthouse)。
