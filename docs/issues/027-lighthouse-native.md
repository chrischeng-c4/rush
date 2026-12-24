# 027 內建 Lighthouse CLI

**版本 1.7 · 2026-12-25 · P0**　GitHub epic [#162](https://github.com/chrischeng-c4/rush/issues/162) · 本文件 [#163](https://github.com/chrischeng-c4/rush/issues/163) · [索引](README.md)

本文件是規格與設計。命令列、設定與 preset 解析、`--list-*`、`--help` 和路由已實作（[#170](https://github.com/chrischeng-c4/rush/issues/170)），Chrome 的啟動、連線與清理也已實作（[#171](https://github.com/chrischeng-c4/rush/issues/171)）；只選 SEO 的 9 項時可以載入頁面並產生 json／csv 報告（[7.5](#75-導覽與收集)），也可以用 `-A` 從已有的 artifacts 產生（[7.4](#74-報告與--a)）；其他要求還不能執行，會說明缺什麼，不啟動 Chrome。工作進度只記在 GitHub。

## 結論

- 2026-12-20 維護者決定：完整版（含效能分數）、內建在 `rush` 執行檔、沒有 Node.js 也能用。這是「不重寫整套 CLI」的例外，與 `gws`、`gh`／`glab` 相同。rush 不附帶瀏覽器。
- 對照版本固定為 [Lighthouse 13.9.1](https://github.com/GoogleChrome/lighthouse/tree/v13.9.1)（commit `a6af78f`，tag 物件 `9f38e86`；當日 npm 的 `latest`）。以下原始碼路徑都相對於它。
- 預設設定有 163 個 audit、29 個 artifact。68 個靠 axe-core（注入原版），49 個要先錄 trace（最難的部分都在這裡）。
- 估計 25,000–35,000 行 Rust（不含另外的測試檔），執行檔增加 2–3 MB（目前 4,312,640 bytes）。兩者都是估計。
- SEO 與 accessibility 可以在沒有 trace 的情況下先交付；best-practices 要先做 trace 擷取（第 13 節）。
- 使用者仍需安裝 Chrome。和官方一樣，沒有指定 `--chrome-flags=--headless` 時會開瀏覽器視窗。
- 最大風險：模擬節流（Lantern）與 trace 分析要逐值相同；上游每幾週發版；Chrome 更新會改變結果。
- 維護者 2026-12-21 的決定見[第 12 節](#12-決定)。只支援 macOS。

## 1. 範圍

「完整」指官方 13.9.1 的 `lighthouse` 指令：第 2 節的旗標、json／html／csv 輸出、結束狀態，以及預設設定加 `--preset`（`perf`、`experimental`、`desktop`）能執行到的全部 audit。

不在範圍內：Node 函式庫介面（`import lighthouse`）、user flow（timespan、snapshot，CLI 沒有入口）、flow report、treemap／trace viewer 網站、錯誤回報（Sentry）。

不支援 JavaScript 的自訂設定與 plugin（[D2](#12-決定)）。

## 2. 命令列

來源：[`cli/cli-flags.js`](https://github.com/GoogleChrome/lighthouse/blob/v13.9.1/cli/cli-flags.js)、`cli/bin.js`、`cli/run.js`、`cli/printer.js`。

用法：`lighthouse <url...> <options>`。

| 群組 | 旗標 |
|---|---|
| 一般 | `--help`、`--version`、`--cli-flags-path`（JSON 檔，命令列優先） |
| 紀錄 | `--verbose`、`--quiet` |
| 列出後結束 | `--list-all-audits`、`--list-locales`、`--list-trace-categories` |
| 設定 | `--config-path`、`--preset perf\|experimental\|desktop`（有 `--config-path` 時忽略）、`--only-audits`、`--only-categories`、`--skip-audits`（逗號分隔）、`--plugins` |
| Chrome | `--chrome-flags`、`--chrome-ignore-default-flags`、`--port`（0）、`--hostname`（`127.0.0.1`） |
| 模擬 | `--form-factor mobile\|desktop`、`--screenEmulation.{mobile,width,height,deviceScaleFactor,disabled}`、`--emulatedUserAgent` |
| 節流 | `--throttling-method devtools\|provided\|simulate`、`--throttling.{rttMs,throughputKbps,requestLatencyMs,downloadThroughputKbps,uploadThroughputKbps,cpuSlowdownMultiplier}` |
| 載入 | `--max-wait-for-load`、`--blocked-url-patterns`、`--disable-storage-reset`、`--extra-headers`（JSON 字串或檔案）、`--disable-full-page-screenshot`、`--ignore-status-code`、`--additional-trace-categories`、`--debug-navigation` |
| 分段執行 | `-G, --gather-mode [dir]`、`-A, --audit-mode [dir]`、`--save-assets`、`--precomputed-lantern-data-path`、`--lantern-data-output-path` |
| 批次 | `--url-file`（每行一個，`#` 開頭略過）、`--fail-fast` |
| 輸出 | `--output json\|html\|csv`（可多個，預設 `html`）、`--output-path`、`--view`、`--locale` |
| 其他 | `--enable-error-reporting`、`--channel`（`cli`） |

要保留的行為：

- 不認識的旗標**不報錯**（實測 `--bogus=1` 後仍 exit 0）。`--bogus URL` 會把 URL 當成旗標的值。
- 只有 `--output json` 且單一 URL、沒有 `--output-path` 時寫到 stdout。其他情況寫到目前目錄的檔案，檔名由 URL 與時間組成（`report/generator/file-namer.js`）。多種輸出時檔名是 `<前綴>.report.<副檔名>`。
- 多個 URL 不能搭配 `-G`／`-A`；有給 `--output-path` 時它必須是既有資料夾。
- `--output-path=stdout` 是特殊值，強制寫到 stdout。
- 單一輸出加 `--output-path`（不是資料夾）時檔名照原樣使用；多輸出時去掉副檔名再加 `.report.<副檔名>`。
- yargs 的行為：布林旗標可用 `--no-xxx` 否定；`--only-audits` 與 `--onlyAudits` 兩種寫法都接受。
- `-G`／`-A` 不給資料夾時用 `./latest-run/`。
- `--chrome-flags` 用 `yargs-parser` 拆解，並去掉包住整串的引號（`cli/run.js` 的 `parseChromeFlags`）。
- `--help` 依終端寬度換行（yargs）；比對時固定 80 欄。
- `--port` 非 0 時，官方先試連該埠，沒有 Chrome 就自己在該埠啟動一個（實測 exit 0）。`--hostname` 不是 `localhost`、`127.0.0.1` 或 `*.localhost` 時只連接，不啟動。
- `--save-assets` 與 `-G` 寫出 `artifacts.json`、`trace.json`、`devtoolslog.json` 等（`core/lib/asset-saver.js`）。
- 紀錄寫到 stderr；`--quiet` 時成功的執行 stderr 為空（實測）。

### 2.1 輸出格式

| 格式 | 內容 |
|---|---|
| json | LHR。頂層欄位：`lighthouseVersion`、`requestedUrl`、`mainDocumentUrl`、`finalDisplayedUrl`、`finalUrl`、`fetchTime`、`gatherMode`、`runtimeError`（有錯時）、`runWarnings`、`userAgent`、`environment`、`audits`、`configSettings`、`categories`、`categoryGroups`、`stackPacks`、`entities`、`fullPageScreenshot`、`timing`、`i18n`。每個 audit 依 `scoreDisplayMode` 有 `binary`、`numeric`、`metricSavings`、`informative`、`notApplicable`、`manual`、`error` |
| html | `report/assets/standalone-template.html` 代入 LHR JSON、`dist/report/standalone.js`、CSS 與樣板（`report/generator/report-generator.js`） |
| csv | 三段：執行資訊、類別分數、逐項 audit（`category,audit,score,displayValue,description`） |

`environment` 含 `benchmarkIndex`（執行當下量的 CPU 指標）與 `credits`（`axe-core`、`ard` 版本）。

### 2.2 結束狀態

| 狀態 | 情況 | 依據 |
|---|---|---|
| 0 | 成功；`--list-*`、`--help`、`--version` | 實測 |
| 1 | 參數錯誤（沒有 URL、`--output` 值不對） | 實測 |
| 1 | `runtimeError`（HTTP 404、頁面連不上等）。**報告照樣輸出**，之後 stderr 印 `Runtime error encountered: …` | 實測 |
| 1 | 連不上 Chrome 的除錯埠：`Runtime error encountered: Failed to fetch browser webSocket URL from …` | 實測 |
| 130 | SIGINT；Chrome 與暫存設定檔有清掉 | 實測 |
| 143 | SIGTERM | 原始碼（`chrome-launcher` 的 `terminationListener`） |

批次執行時回傳第一個錯誤的狀態。

`cli/run.js` 另有 67（`CRI_TIMEOUT`，除 `lh-error.js` 的定義外沒有任何地方丟出）與 `Unable to connect to Chrome`（`ECONNREFUSED`，13.9.1 用 `puppeteer.connect`，實測得到的是上表的訊息）兩個分支。兩者視為走不到，不列為要複製的行為。

`CHROME_PATH` 指向不存在的路徑時，官方改用偵測到的 Chrome 並 exit 0（實測）。

## 3. audit 與 gatherer

預設設定見 [`core/config/default-config.js`](https://github.com/GoogleChrome/lighthouse/blob/v13.9.1/core/config/default-config.js)。完整清單與逐項做法在[附錄 A](#附錄-aaudit-清單)，artifact 在[附錄 B](#附錄-bartifact-清單)。分類依序判定：需要 axe-core → 需要 trace → 需要在頁面執行 JS → 純計算（只用 CDP 事件與回應）。判定時沿著 gatherer 的相依遞移（例如 `SourceMaps` → `Scripts` → `Trace`）。沒有任何 artifact 的是手動項目。navigation 模式的 LHR 有 162 項（`interaction-to-next-paint` 只用於 timespan）。

| 類別 | 權重（`default-config.js`） |
|---|---|
| performance（50 項） | FCP 10、LCP 25、TBT 30、CLS 25、Speed Index 10；其餘 0 |
| accessibility（77 項） | 0（19 項）、1（4 項）、3（5 項）、7（31 項）、10（18 項） |
| best-practices（21 項） | `is-on-https`、`deprecations`、`third-party-cookies` 各 5；其餘為 3（1 項：`paste-preventing-inputs`）、1（9 項）、0（8 項） |
| seo（11 項） | `is-crawlable` 4.04，其餘 1 |
| agentic-browsing（7 項） | 各 1 |

類別分數是有權重項目的加權平均，四捨五入到小數兩位；`notApplicable`、`informative`、`manual` 的權重當 0。任一個有權重的 audit 是 `error`（score `null`）時，整個類別分數是 `null`（`core/scoring.js`）；用分數讓檢查失敗的工具要處理這種情況。

`--only-audits` 全部是 axe 規則名稱時，axe 只跑那些規則；否則跑完整組（`core/gather/gatherers/accessibility.js`）。

`--list-all-audits` 另列 4 個預設不執行的：`autocomplete`（`experimental` preset）、`insights/slow-css-selector-insight`、`oopif-iframe-test-audit`、`predictive-perf`。

## 4. 授權

從上述版本安裝下來的套件中的授權檔確認。

| 來源 | 版本 | 授權 | 用法 | 條件 |
|---|---|---|---|---|
| Lighthouse（含 `dist/report`、樣板、語系、頁面函式） | 13.9.1 | Apache-2.0；npm 套件與 git tag `v13.9.1` 根目錄都沒有 NOTICE | 改寫與內嵌 | 附授權全文；保留著作權聲明；改過的檔案註明已修改 |
| `@paulirish/trace_engine`（Lantern、insights、trace 處理） | 0.0.72 | BSD-3-Clause（Chromium Authors） | 改寫 | 原始碼與二進位散布都附聲明 |
| `core/lib/cdt` 的包裝檔（`Common.js`、`Platform.js`、`SDK.js`） | — | Apache-2.0（Google LLC，SPDX 檔頭） | 若改寫 | 同 Apache-2.0 |
| `core/lib/cdt/generated/ParsedURL.js`、`SourceMap.js` | — | BSD-3-Clause（檔內全文；Google Inc. 2012、Chromium Authors 2021），含不得用 Google 名義背書的條款 | 若改寫 | 附版權行與條文 |
| [axe-core](https://github.com/dequelabs/axe-core/tree/v4.14.1) | 4.14.1 | **MPL-2.0**；另有 `LICENSE-3RD-PARTY.txt`（MIT 等） | 原檔內嵌 | 見 4.1 |
| Lighthouse 的 `third-party/axe/valid-langs.js` | — | MPL-2.0 | 內嵌由它產生的代碼清單（7.4） | 與 axe-core 相同的 MPL 義務（4.1） |
| V8 的 `Date.parse`（`src/date/dateparser*`） | 14.6.202.34 | BSD-3-Clause | 改寫（7.4） | 附聲明 |
| Lighthouse 的 `third-party/ard` | — | Apache-2.0（上游 [ards-project/ard-spec](https://github.com/ards-project/ard-spec) 也是） | 改寫 | 同 Apache-2.0 |
| `third-party-web`（第三方網站清單） | 0.30.0 | MIT | 內嵌 `dist/entities-nostats.json` 原檔、改寫查找 | 附聲明 |
| `js-library-detector` | 6.7.0 | MIT | 原檔注入頁面 | 附聲明 |
| `lighthouse-stack-packs` | 1.12.3 | Apache-2.0 | 內嵌 | 同 Apache-2.0 |
| `speedline-core`、`image-ssim` | 1.5.0、0.2.0 | MIT | 改寫（Speed Index） | 附聲明 |
| `jpeg-js` | 0.4.4 | BSD-3-Clause | 改寫或改用系統解碼 | 改寫時附聲明 |
| `csp_evaluator` | 1.1.8 | Apache-2.0 | 改寫 | 同 Apache-2.0 |
| `robots-parser`、`http-link-header` | 3.0.1、1.1.4 | MIT | 改寫（7.4、7.5） | 附聲明 |
| `intl-messageformat`、`@formatjs/*` | 12.2.2、3.5.23 | BSD-3-Clause、MIT | 只參考行為，不取用程式碼（7.2） | 不需要 |
| web-features（`core/lib/baseline` 的資料） | 2026-12-03 的資料 | 套件內只有日期，沒有授權檔；[上游 repo](https://github.com/web-platform-dx/web-features) 是 Apache-2.0 | 內嵌 | 同 Apache-2.0 |
| `tldts-icann`（判斷根網域，用於第三方分類與 `resource-summary`） | 7.6.10 | MIT | 內嵌資料、改寫查找 | 附聲明 |
| `tldts-icann` 內的 [Public Suffix List](https://github.com/publicsuffix/list) 資料 | commit `12c041c`（tldts v7.6.10 的 submodule） | **MPL-2.0** | 內嵌 ICANN 段的規則（7.1） | 與 axe-core 相同的 MPL 義務（4.1） |
| `trace_engine/third_party/legacy-javascript` | — | 目錄內沒有授權檔；資料對照 core-js／Babel | 若改寫 | 移植前確認，確認不了就自行產生 |
| `devtools-protocol` | 0.0.1774225 | BSD-3-Clause | 只有用它產生 CDP 型別時 | 附聲明 |
| web-vitals | — | 13.9.1 **沒有用到**（原始碼與相依都沒有） | — | — |

`puppeteer-core`（Apache-2.0）的工作由 rush 自己做，只參考行為。`chrome-launcher` 1.2.3（Apache-2.0）的預設旗標與尋找順序、`yargs-parser` 22.0.0（ISC）拆解旗標的部分是改寫，已附聲明（#171）。「Lighthouse」是 Google 的專案名稱，商標使用限制未查證。

**現有缺口。** rush 已相依 `ring`（macOS）與 `libc`，repo 只有 `LICENSE`，沒有 `THIRD_PARTY_NOTICES`。補上它是獨立的先行工作（第 13 節項目 0），不屬於本文件的 PR。

做法：`THIRD_PARTY_NOTICES` 與各授權全文隨原始碼與發行檔散布，並由 `rush --licenses` 以未壓縮文字輸出（`lighthouse --help` 不變）。移植的檔案在檔頭註明來源檔案、版本與原著作權行。

### 4.1 axe-core：注入原版或用 Rust 改寫

| | 注入原版 `axe.min.js` | 用 Rust 改寫 |
|---|---|---|
| 授權 | MPL-2.0 是逐檔 copyleft：rush 其他檔案維持 MIT。義務見下 | 逐段移植仍是衍生作品，那些 Rust 檔必須用 MPL-2.0。只照規格獨立實作才不受限，實際上難以主張 |
| 大小 | 653,780 bytes；gzip 182,211 | 規則與 DOM／ARIA／色彩對比邏輯要全部重寫；行數未估 |
| 結果 | 與官方相同（同一份程式、同一組設定） | 一定有差異，要逐規則追版本 |
| 執行 | 在頁面內跑 | 仍要在頁面取 DOM、樣式與版面 |

散布時的 MPL 義務（採保守解讀：壓縮過的 `axe.min.js` 與放進執行檔資料段的版本都是 Executable Form，§3.2(a)）：

1. **提供原始碼。** `axe.min.js` 不是適合修改的形式，npm 套件也沒有 `lib/`。每個 rush release 附上 `v4.14.1` 的原始碼 tarball，不只連到上游 tag（tag 可能消失，責任在散布者）。`THIRD_PARTY_NOTICES` 寫取得方式。
2. **版權檔頭。** `axe.min.js` 檔頭要求每一份散布都含整段聲明。除了留在內嵌資料裡，另以未壓縮文字收進 `rush --licenses`。
3. 修改這個檔案就要公開修改（目前不打算改）。
4. **第三方聲明**（`LICENSE-3RD-PARTY.txt`）：
   - MIT：colorjs.io（Lea Verou、Chris Lilley）、core-js-pure（Denis Pushkarev）、css-selector-parser（Dulin Marat）、doT.js（Laura Doktorova，含 aefxx 的 jQote2 部分）、emoji-regex（Mathias Bynens）、es6-iterator、event-emitter、lru-queue（Mariusz Nowak）、es6-promise（Yehuda Katz、Tom Dale、Stefan Penner 與貢獻者）、is-promise（Forbes Lindesay）、typedarray（Linden Research、Joshua Bell）、weakmap-polyfill（polygonplanet）。
   - ISC：d、es5-ext、es6-symbol、es6-weak-map、ext、memoizee、next-tick、timers-ext、type（Mariusz Nowak／@medikoo）。

PSL 同樣處理：所用版本的原始清單放在 `third_party/ported/public-suffix-list-12c041c/`，隨原始碼散布，聲明 MPL-2.0。`valid-langs.js` 也是，放在 `third_party/ported/axe-core-valid-langs/`。

**採用注入原版。** 設定比照 `core/gather/gatherers/accessibility.js`（`wcag2a`、`wcag2aa` 加指定開關，`noHtml`、`elementRef`）。

## 5. 效能分數

### 5.1 需要的資料

- **Trace**：CDP `Tracing`，`ReturnAsStream`，`sampling-frequency=10000`。類別以 `--list-trace-categories` 為準（`devtools.timeline`、`blink.user_timing`、`loading`、screenshot 等 17 個，另有排除用的 `-*`）。
- **網路紀錄**：CDP `Network`／`Page` 事件（devtoolslog），含各請求的時間、大小、優先序、initiator。
- 測試頁面的 trace 約 1.4 MB；大型網站會是數十 MB（推測），要串流解析。

### 5.2 三種節流

| `--throttling-method` | 做法 | 等待時間 |
|---|---|---|
| `simulate`（預設） | 不節流載入一次，再用 Lantern 模擬 slow 4G：RTT 150 ms、1,638.4 Kbps、CPU 慢 4 倍 | FCP 與 load 後各等 1,000 ms |
| `devtools` | `Network.emulateNetworkConditions`（562.5 ms、1,474.56 Kbps 下行、675 上行）加 `Emulation.setCPUThrottlingRate` 4，量實際值 | 各 5,250 ms |
| `provided` | 不節流，量實際值 | 各 5,250 ms |

desktop preset 用 `desktopDense4G`（RTT 40 ms），畫面 1350×940；mobile 是 412×823、DPR 1.75。

### 5.3 指標來源

| 指標 | `simulate` | `devtools`／`provided` | 來源 |
|---|---|---|---|
| FCP | Lantern：依相依圖做樂觀與悲觀兩種模擬再加權 | trace 的觀測值 | `computed/metrics/*first-contentful-paint.js`、trace_engine `lantern/` |
| LCP | Lantern | trace | 同上 |
| TBT | Lantern 模擬的主執行緒長任務，FCP 到 TTI 之間超過 50 ms 的部分 | trace | `computed/metrics/total-blocking-time.js` |
| CLS | 一律用 trace 的 layout shift，不模擬 | 同左 | `computed/metrics/cumulative-layout-shift.js` |
| Speed Index | 觀測到的 Speed Index（截圖影格的視覺進度）與 Lantern 的 FCP 估計加權，係數隨 RTT 調整 | speedline-core 依截圖算 | `computed/speedline.js`、`lantern/metrics/SpeedIndex.js` |

### 5.4 計分

每個指標用對數常態曲線（`shared/statistics.js` 的 `getLogNormalScore`）：給定 `p10`（得 0.9 分）與 `median`（得 0.5 分），σ 由兩點決定，分數是 `(1 − erf(z)) / 2`，再夾在所屬區間（≥0.9、0.5–0.9、<0.5）。

| 指標 | 權重 | mobile p10 / median | desktop p10 / median |
|---|---|---|---|
| FCP | 10 | 1800 / 3000 ms | 934 / 1600 |
| LCP | 25 | 2500 / 4000 | 1200 / 2400 |
| TBT | 30 | 200 / 600 | 150 / 350 |
| CLS | 25 | 0.1 / 0.25 | 同左 |
| Speed Index | 10 | 3387 / 5800 | 1311 / 2300 |

### 5.5 最難、最可能與官方不同的部分

1. **Lantern**（trace_engine `lantern/` 約 3,300 行 JS）：相依圖、TCP 慢啟動、連線池、HTTP/2、DNS 快取。排序或同值處理的小差異會累積成數百毫秒。
2. **Trace 處理與 17 個 insight**（`handlers/` 約 6,000 行、`insights/` 約 4,400 行）。
3. **Speed Index**：要解 JPEG 截圖並比對相似度。改用 macOS ImageIO 解碼可能和 `jpeg-js` 有像素差異（推測，需實測）。
4. **浮點與排序**：JavaScript 的排序穩定性、`Math` 函式、`Intl` 數字格式要重現。
5. **unused／unminified、source map、legacy JavaScript**：依賴 tokenizer 的逐字行為。

## 6. Chrome 控制

### 6.1 尋找與啟動

- 順序比照 `chrome-launcher` 1.2.3 的 `darwinFast`：`CHROME_PATH`、`LIGHTHOUSE_CHROMIUM_PATH`、`/Applications` 的 Chrome Canary、`/Applications` 的 Chrome。取第一個存在的路徑。之後官方掃描 LaunchServices 的整份登錄（`lsregister -dump`）；rush 只再看 `~/Applications` 的 Canary 與 Chrome。都沒有時印 `Runtime error encountered: No Chrome installations found.`、exit 1。
- 上述變數、`HEADLESS`、`TMPDIR` 與 Chrome 的環境，都取自該命令的環境（含 `CHROME_PATH=... lighthouse` 的寫法）。
- 旗標比照 `chrome-launcher` 的 `DEFAULT_FLAGS`（停用擴充、同步、背景網路、元件更新，`--password-store=basic`、`--use-mock-keychain`、`--no-first-run` 等），再加 `--chrome-flags` 與 `--enable-features=DevToolsWebMCPSupport`。`--chrome-ignore-default-flags` 時不加 `DEFAULT_FLAGS`。
- 順序：`DEFAULT_FLAGS`、`--remote-debugging-pipe`、`--user-data-dir`、`--headless`（有 `HEADLESS` 時）、`--chrome-flags`、`about:blank`。
- `--chrome-flags` 的拆解比照 `cli/run.js` 的 `parseChromeFlags`：每一個值先去掉包住整串的引號，再全部用空白接起來拆解。同一個旗標給多次時，值用逗號接成一個（使用者的 `--enable-features=X` 因此與 `DevToolsWebMCPSupport` 合併）；沒有值又重複的旗標變成 `--x=true,true`。不是旗標的字忽略。固定結果在 `tests/fixtures/lighthouse/official/cli/chrome-flags.json`。
- 和官方一樣，預設開視窗（[D3](#12-決定)）。要 headless 時用 `--chrome-flags="--headless"`（或 `=new`）。比照 `chrome-launcher`，環境變數 `HEADLESS` 有值時也加上 `--headless`。rush 不自行加這個旗標。
- Chromium 159 只看有沒有 `headless` 開關，不看值（[`headless_mode_util.cc`](https://github.com/chromium/chromium/blob/159.0.8154.110/chrome/browser/headless/headless_mode_util.cc) 的 `HasSwitch`），所以 `--headless=false` **仍是 headless**；rush 原樣傳給 Chrome，沒有特殊約定。
- 沒有畫面的環境（SSH、CI 沒有桌面工作階段）不加 `--headless` 時，比照官方：rush 照樣啟動，Chrome 的結果就是結果；啟動或連線失敗時 exit 1。不論哪一種，逾時都不得卡住。實測（2026-12-24，GitHub 的 macOS 26.7.3 主機，Chrome 159.0.8154.59，各 3 次，從啟動到讀出版本並清理完）：**照常執行，沒有失敗或卡住，也沒有殘留行程。**

  | 環境 | `launchctl managername` | 不加 `--headless` | `--headless` |
  |---|---|---|---|
  | 一般 CI 步驟（主機其實有桌面工作階段） | Aqua | 0.9–3.3 秒 | 0.7–0.9 秒 |
  | 背景服務，使用者同時有桌面工作階段 | System | 1.0 秒 | 0.7 秒 |
  | 背景服務，使用者從未登入桌面 | System | 9.2–10.9 秒 | 0.6–1.0 秒 |

  最後一種最接近沒有人登入的 SSH；SSH 連線本身沒有另外測。它比 headless 慢約 10 秒，仍在 25 秒的上限內。只量到啟動與連線，還沒量稽核頁面。

### 6.2 暫存設定檔與清理

- 每次執行用 `mkdtemp` 在 `TMPDIR` 建 `lighthouse.XXXXXXX`（0700），傳 `--user-data-dir`。Chrome 的 stdout 與 stderr 寫到其中的 `chrome-out.log`、`chrome-err.log`。rush **不接受** `--chrome-flags` 覆寫它，也不讀使用者的 Chrome 設定檔、cookie 或登入狀態。
- **當機回報的資料庫也放進暫存目錄。** 只給 `--user-data-dir` 時，Chrome 在 macOS 上仍把 Crashpad 資料庫開在使用者平常的設定檔（`~/Library/Application Support/Google/Chrome/Crashpad`；實測 159，官方版也是這樣）。rush 設定 `BREAKPAD_DUMP_LOCATION=<暫存目錄>/Crashpad`（`chrome/app/chrome_crash_reporter_client.cc`）。`--disable-crashpad-for-testing` 在 macOS 上沒有作用。
- **Chrome 自己另建的暫存目錄也放進去。** Chrome 把 SingletonSocket 放在系統暫存區的 `com.google.Chrome.XXXXXX`，被 SIGKILL 時不會刪除（官方版會這樣留下目錄）。rush 設定 `MAC_CHROMIUM_TMPDIR=<暫存目錄>`（`base/files/file_util_apple.mm`），所以會一起刪除。
- **不留下 app 複本。** Chrome 啟動時在 `$(getconf DARWIN_USER_TEMP_DIR)../X/com.google.Chrome.code_sign_clone/` 建一份自己的 app 複本，只有自行關閉時才刪除，被 SIGKILL 就留下（`chrome/browser/mac/code_sign_clone_manager.mm`；實測 159）。這個位置無法指定，所以 rush 把 `MacAppCodeSignClone` 加進最後一個 `--disable-features`（Chrome 只看最後一個），沒有就自己加一個。
- Chrome 放在自己的 process group。正常結束、錯誤、逾時、panic、SIGINT、SIGTERM、SIGHUP、SIGQUIT 都要終止整個 group 並刪除暫存目錄。
- 終止的順序：對 group 送 SIGKILL（與官方相同），回收 Chrome，等到沒有任何行程屬於這個 group、也沒有任何行程有 `--<名稱>=<暫存目錄>…` 形式的參數，再刪除目錄。後一個條件是因為 `chrome_crashpad_handler` 呼叫 `setsid`，不在 group 內；它在 Chrome 結束後自行結束。1 秒後還在的，依 PID 個別終止；只是開著目錄內檔案的行程（例如 `tail`）不算在內。實測 headless 從 SIGKILL 到全部消失約 0.4 秒。
- 訊號原本是預設處置時，rush 清理後以 130（SIGINT）、143（SIGTERM）、129（SIGHUP）、131（SIGQUIT）結束，命令列後面的命令不執行。原本忽略的訊號照樣忽略。zsh 模式（agent、zsh shim）自己處理 SIGHUP 和 SIGQUIT，這裡視為預設處置；有 `EXIT` trap 時，SIGHUP 清理後執行 trap，以狀態 1 結束（#215，見 011）。SIGQUIT 即使有 `EXIT` trap，也是清理後直接以 131 結束，不執行 trap。shell 有 trap 或在互動模式時，`lighthouse` 結束並回傳同樣的狀態，之後由 shell 處理。
- rush 被 `SIGKILL` 時：實測（Chrome 159.0.8154.110、macOS、headless、只開 `about:blank`、3 次）pipe 兩端關閉後 Chrome 約 12–13 秒自行結束。結束後 1 秒仍有一個 utility 子行程，之後消失。不加 `--headless` 時（上表的三種環境各 1 次）0.3–2.4 秒內全部消失。暫存目錄留著，由下次啟動 Chrome 前清理。只清同時符合這些條件的 `lighthouse.*`：是真的目錄、擁有者是自己、權限 0700、含 rush 寫的 `rush.pid`、其中的行程已不存在，而且沒有上述形式的行程在用它。
- 因此正常路徑不能依賴 EOF：rush 要主動終止整個 process group 並等它結束。

### 6.3 連線：pipe

| | `--remote-debugging-pipe` | WebSocket（`--remote-debugging-port`） |
|---|---|---|
| 需要 | `pipe(2)`、把 fd 3／4 交給子行程、以 NUL 分隔的 JSON。`libc` 就夠 | TCP、HTTP upgrade、frame 與 masking，要自己寫（rush 沒有 WebSocket 相依；系統 libcurl 是否支援未查證） |
| 安全 | 不開本機 port | 本機任何行程可連 |

**採用 pipe。** 連線後先送 `Browser.getVersion`，有回應才算啟動完成。`--port`／`--hostname`（連到已開的 Chrome）依 [D4](#12-決定) 處理。

子 target（iframe、worker）用 `Target.setAutoAttach` 的 flatten session。用到的 domain：`Page`、`Network`、`Runtime`、`DOM`、`CSS`、`Debugger`、`Profiler`、`Tracing`、`IO`、`Emulation`、`Audits`、`Storage`、`Target`、`Log`、`Animation`、`Browser`、`DOMDebugger`、`WebMCP`。

### 6.4 Chrome 版本

驗證過的版本只有比對用的那一版（目前 159）。舊版缺少某個 domain 或 API 時比照官方：gatherer 失敗時，用到它的 audit 是 `error`，整體不失敗（`core/runner.js`）；類別分數因此可能是 `null`。pipe 連線本身是 Chrome 的既有功能，最低可用版本未查證。

WebMCP 的 API 在 Chrome 150–161 之間搬了位置（`core/gather/gatherers/webmcp.js` 的註解），所以 agentic-browsing 的結果會隨 Chrome 主版本改變。

### 6.5 逾時

`--max-wait-for-load` 預設 45,000 ms，FCP 30,000 ms，網路與 CPU 靜止各 1,000 ms（第 5.2 節）。每個 CDP 命令另有逾時（預設 30,000 ms，`core/gather/session.js`；個別 gatherer 會改），逾時回報 `PROTOCOL_TIMEOUT`（`Waiting for DevTools protocol response has exceeded the allotted time. (Method: …)`），不得卡住。

啟動的上限是 25 秒（官方是每 500 ms 試一次，共 50 次）。Chrome 提早結束時不等到上限，立刻失敗並附上 `chrome-err.log` 的最後幾行。

## 7. 對 agent 路徑與執行檔的影響

- **啟動成本不變。** 只有命令名稱是 `lighthouse` 時才進入這個模組。不加靜態建構、不在啟動時解壓或配置；資料放唯讀段，用到才解壓。每個實作 PR 用 `true` 比較改動前後的啟動 CPU time。
- **相依：不新增 crate。** 解壓用現有的 `src/zlib_ffi.rs`（`dlopen` 系統 `libz`）。它用 `inflateInit_`，只能解 **zlib 格式**，不能解 gzip。壓好的 zlib 檔直接 commit（`build.rs` 沒有壓縮功能），另以測試解壓後比對來源的雜湊。這依賴系統有 `libz`；目前只做 macOS。JSON 解析可重用 `src/jq.rs` 的型別或抽出共用（大型 trace 需要另寫串流解析）。JPEG 解碼見 5.5。
- **長時間執行在用戶端行程**，不經 daemon。
- **大小（估計）。** 改動前 release 版 4,312,640 bytes。下表用 gzip -9 量，zlib 格式大小相近。

| 資料 | 原始 | gzip -9 |
|---|---|---|
| `axe.min.js` | 653,780 | 182,211 |
| `standalone.js` | 191,830 | 49,757 |
| 報告 CSS 與樣板 | 104,312 | 24,256 |
| `en-US.json`（含 trace_engine 與 stack packs 的訊息） | 253,426 | 44,227（zlib） |
| `zh-TW.json`（同上） | 247,949 | 49,438（zlib） |
| Public Suffix List 的 ICANN 規則 | 77,749 | 27,648（zlib） |
| 授權與聲明文字（`--licenses` 要未壓縮） | — | 約 50,000（估計，不壓縮） |
| third-party-web `entities-nostats.json` | 205,264 | 41,406（zlib） |
| stack packs 的圖示與設定、library 偵測 | — | 約 32,500 |
| 其他（trace_engine 的其他字串、baseline、頁面函式） | — | 約 40,000（估計） |

資料合計約 540 KB（含 zh-TW、PSL、聲明）；最後兩列的估計可能有一部分和語言檔重複。1.4 版以前把 third-party-web 寫成 107,902 bytes，那是官方沒有用到的 `entities-httparchive-nostats.json`。全部 48 個語系檔合併約 2.5 MB（gzip）。程式碼估計 +1.5–2.5 MB。**合計 +2–3 MB**，含 en-US 與 zh-TW。上限 +4 MB（[D7](#12-決定)）。

- **程式量（估計）**：CLI 與設定 2,500、CDP 與 Chrome 2,000、gatherer 3,500、非 insight 的 audit 6,000、insight 4,000、trace 處理 5,000、Lantern 3,500、Speed Index 與影像 1,000、ICU 與語系 1,000、報告 1,500，約 30,000 行 Rust（範圍 25,000–35,000），`tests/` 的測試另計。現有 `src/` 有 103 個 `.rs` 檔、95,924 行（含檔內的測試），約增加三成。依據是官方 `core/` 約 45,000 行 JS 加上實際會用到的 trace_engine。

### 7.1 內嵌資料

- 檔案在 `src/lighthouse/data/*.z`，由 `scripts/lighthouse-data.py` 產生並直接 commit。`src/lighthouse/data/sources.tsv` 每行記錄：檔名、來源、來源檔的 SHA-256、解壓後的 SHA-256。測試解壓後比對雜湊；沒有改過的檔案兩個雜湊相同。
- `en-US.z`、`zh-TW.z`、`entities.z` 是上游原檔，沒有修改。
- `suffixes.z` 是 PSL 的 ICANN 段：去掉註解、非 ASCII 的規則改成 punycode（查找的主機名稱已是 ASCII）、排序、一行一條。`*.X` 另加一條 `X`，和 `tldts-icann` 相同（例如 `kawasaki.jp` 本身也是公共後綴）。產生時和 `tldts-icann` 7.6.10 的規則比對，兩者要相同。
- 只在用到時解壓；沒有執行 `lighthouse` 時不讀取。

### 7.2 訊息與語言

- 訊息以官方的鍵（`路徑 | 名稱`）查找。目前的語言沒有該訊息時用英文。zh-TW 比英文少 10 條，這時的結果和官方相同。
- 只做官方訊息用到的 ICU 語法：`{名稱}`、`{名稱, number, bytes｜milliseconds｜seconds}`、`{名稱, plural, =N {…} other {…}}`、`#` 與引號。遇到其他語法時報錯，不輸出錯的文字；測試檢查兩個語言檔的每一條都能處理。
- 數字格式在英文與繁體中文相同：千分位逗號，照最短的十進位表示四捨五入（`Intl.NumberFormat` 的行為）。

### 7.3 URL

- 依 [WHATWG URL](https://url.spec.whatwg.org/) 實作，結果和官方用的 `URL` 相同。固定案例由 Node 產生（`scripts/lighthouse-unit-cases.mjs`）。
- 主機名稱含非 ASCII 字元時，用系統的 ICU（`libicucore` 的 `uidna_nameToASCII_UTF8`，`dlopen`，SDK 有公開標頭）轉換；全部是 ASCII 時只轉小寫，不檢查 `xn--`（Node 也是這樣）。各版本的 Unicode 資料不同，罕用字元的結果可能和 Node 不同。這種名稱解碼後超過 16,384 bytes 時和 Node 一樣視為無效；系統 ICU 的時間隨長度的平方增加，所以先檢查長度。單一標籤超過約 1,000 個字元時，系統 ICU 不接受而 Node 接受；這種主機無法解析，不處理。
- 根網域照 `tldts` 的 `getDomain`；主機是 IP 或沒有根網域時用主機名稱本身。

### 7.4 報告與 `-A`

**目前的支援範圍。** 下列條件都成立時由 rush 產生報告；否則 exit 1，說明缺什麼，不輸出報告：

- 只有一個 URL，沒有 `-A` 也沒有 `-G`（7.5）；或有 `-A`，沒有 `-G`。多個 URL 與 `-G` 還不支援（#181）。
- 選到的 audit 都在這 9 項內：`canonical`、`crawlable-anchors`、`hreflang`、`http-status-code`、`is-crawlable`、`link-text`、`meta-description`、`robots-txt`、`structured-data`。
- `--output` 只有 `json`、`csv`。預設的 `html` 還不支援（#176）。
- 沒有 `--save-assets`、`--lantern-data-output-path`、`--precomputed-lantern-data-path`。

**讀取。** `-A[=目錄]` 讀 `artifacts.json` 與 `devtoolslog.json`，預設目錄是 `latest-run`。這 9 項不需要 `trace.json`，所以不讀。同名的 `.gz` 檔存在時優先讀它（官方的 API 會寫這種檔案）。artifacts 記錄的設定和這次不同時報錯，和官方相同（忽略 `locale`、`gatherMode`、`auditMode`、`output`、`channel`）。差異在 `extraHeaders` 時不顯示標頭的值。

**損壞的 artifacts。** 報告只有完整與不寫兩種。`artifacts.json` 沒有 `URL` 或 `GatherContext`、`devtoolslog.json` 不是事件的列表或事件缺少要讀的內容，或 artifacts 內有這一版不認得的錯誤代碼時，exit 1，不寫報告；官方在這些情況幾乎都會失敗，但訊息是 JavaScript 的 `TypeError`；少數它用不到的殘缺事件不影響官方，rush 仍拒絕。Chrome 產生的紀錄不會有這種事件。單一 artifact 缺少 audit 要讀的內容時，只有該 audit 是 `error`，和官方相同，訊息不同；列表中的個別項目缺少欄位（例如 robots 的 `meta` 沒有 `node`）時官方也是 `error`，rush 照常檢查。網頁文字可能含半個字元（單獨的 surrogate），Rust 的字串放不下，換成 U+FFFD。

**輸出。** 與官方相同：

- 只有一種輸出且是 `json`，又沒有 `--output-path` 時寫到 stdout；其他情況寫檔。檔名是 `<主機><路徑>_<本地時間>.report.<格式>`；`--output-path` 是目錄時放在其中，只有一種輸出時直接用該檔名，多種時去掉副檔名當前綴。
- `-A` 另外把 LHR 寫到 artifacts 目錄的 `lhr.report.json`。
- 檔名的時間用該命令的 `TZ`。
- 有 `runtimeError` 時報告照樣輸出，之後 stderr 印 `Runtime error encountered: …`，exit 1。
- `--quiet` 時不寫紀錄。
- stdout 是終端機時，JSON 的控制字元與改變文字方向的字元寫成 `\u009b` 的形式（內容不變），CSV 則去掉。寫檔或接到管線時和官方相同。
- 刻意不同：`--output-path=.json` 配多種格式時，官方寫到工作目錄旁邊的 `<工作目錄>.report.*`，rush 寫在工作目錄內。`timing` 沒有 `lh:config*` 與 `lh:computed:*`。`textLang` 是 `constructor` 這類 JavaScript 內建屬性名稱時，官方的 `link-text` 會失敗，rush 照常檢查。

**LHR。**

- 訊息先以官方的物件形式（`i18nId`、`values`、`formattedDefault`）放在報告裡，最後一次換成文字，並記下 `i18n.icuMessagePaths`。artifacts 內官方寫的訊息用同一段程式處理。
- 第三方與網域依 7.3 分類，寫入 `entities`。
- rush 自己產生的錯誤，`errorStack` 只有錯誤名稱與訊息，沒有 JavaScript 的呼叫堆疊。artifacts 內的錯誤保留原本的 `errorStack`。
- audit 依官方設定檔的順序排列。
- 語言不是英文（`en-US`、`en`）或 `zh-TW` 時，報告用英文，`configSettings.locale` 是 `en-US`，`runWarnings` 多一條說明（D1）。
- `environment.credits` 有 `rush-native`（D11）。

**`unavailable_after`。** 官方用 V8 的 `Date.parse`，它接受的格式比標準多。rush 依 V8 的規則解析（ISO 8601 與舊格式），固定案例由 Node 產生。沒有時區的時間用該命令的 `TZ`；它和 rush 行程的 `TZ` 不同時由 `/bin/date` 回答。日期來自網頁，所以只問現在前後四天內的時差：距離現在超過兩天的日期不需要時區就能判斷。

**內嵌資料。** `report.z`：9 個 audit 的標題與說明、類別、群組、錯誤定義、stack packs、`link-text` 的字詞，由 `scripts/lighthouse-report-data.mjs` 執行官方套件產生。`langs.z`：axe-core 的語言代碼清單（`hreflang` 用）。

### 7.5 導覽與收集

只收集選到的 audit 需要的 artifacts，加上官方一定會收集的 `Stacks`、`NetworkUserAgent`、`FullPageScreenshot`（`--disable-full-page-screenshot` 時沒有最後一個）。收集完就停止 Chrome，再用 7.4 的同一段程式產生報告。

**流程**（`core/gather/navigation-runner.js`）：

1. URL 不是 `http:`、`https:`、`chrome:`、`chrome-extension:` 時報 `INVALID_URL`，不啟動 Chrome。
2. 開一個新分頁並附加（flatten session）。子 target（`page`、`iframe`、`worker`）自動附加，開啟 `Network`，讓它繼續執行。
3. 到 `about:blank`，量 `BenchmarkIndex` 與裝置像素比。
4. 模擬裝置與 User-Agent、自動關閉對話框、保留原生函式、清除該來源的儲存資料與快取、設定節流、封鎖的 URL 與額外的標頭。
5. 開始記錄 `Page`、`Network`、`Target`、`Runtime` 事件，導覽到 URL。
6. 等到以下都成立：FCP 後與 `load` 後各過了設定的時間、DOMContentLoaded 之後同時進行的請求不超過 2 個並持續設定的時間、主框架沒有重要的請求、CPU 閒置 1 秒。超過 `--max-wait-for-load` 就停止等待並加警告；超過 30 秒沒有 FCP 是 `NO_FCP`。
7. 判斷頁面是否載入失敗（`core/lib/navigation-error.js`）：DNS、連線、狀態碼、憑證、不是 HTML、分頁當掉、沒有回應。失敗時所有 audit 是 `error`，報告有 `runtimeError`，exit 1。
8. 依官方順序執行 gatherer。單一 gatherer 失敗時，只有用到它的 audit 是 `error`；頁面沒有回應或當掉時，其餘的都失敗。

**單一執行緒。** 命令與事件共用一個迴圈：等任何一個回應時，照樣處理對話框、子 target 與網路事件。每次等待都有期限（6.5），也會檢查訊號。

**頁面 JS。** 在頁面執行的函式沿用官方原文：`scripts/lighthouse-page-js.mjs` 執行官方的 gatherer，錄下它送給 Chrome 的程式碼，放進 `page.z`。`Stacks` 用的 `js-library-detector` 也在其中。頁面回傳的字串只當資料。

**`Link` 標頭。** 改寫 `http-link-header` 1.1.4，錯誤訊息相同（會出現在 `runWarnings`）。

**其他不需 trace 的 artifacts。** 下列 12 個由本項實作，但這 9 項用不到，所以現在沒有指令會收集它們；用到它們的 audit 加入時（#175、#176 之後的各項）照 `requiredArtifacts` 收集。順序與階段照官方（`core/gather/runner-helpers.js`）：

| artifact | 何時開始 | 內容 |
|---|---|---|
| `ConsoleMessages` | 導覽前 | `Log`（含 `discouragedAPIUse`）與 `Runtime` 的訊息、例外；導覽結束、解除節流後停止 |
| `InspectorIssues` | 導覽前 | `Audits.issueAdded`，依種類分組；指向紀錄裡沒有的請求者略過 |
| `JsUsage` | 導覽前 | `Profiler` 的函式覆蓋率，停止時取得 |
| `CSSUsage`、`Doctype`、`Inputs`、`IFrameElements`、`ImageElements`、`MainDocumentContent`、`Stylesheets`、`ViewportDimensions` | 導覽後 | 見附錄 B |
| `BFCacheFailures` | 最後 | 前往 `chrome://terms` 再返回；`usePassiveGathering` 時只讀紀錄 |

需要這三個「導覽前」的 artifact 時，才開 `Debugger`（非同步呼叫堆疊，深度 8，略過暫停），停止它們之後關閉（官方一律開）。要 `ConsoleMessages` 時，worker 也開 `Runtime`，否則 Chrome 不給 worker 例外的堆疊；worker 的 `Runtime` 事件不寫入紀錄。`ImageElements` 查 CSS 規則與原始尺寸最多花 5 秒，超過就略過其餘的圖片。`DOM.getDocument` 和 `AnchorElements` 一樣只要最上層。

**比對這些 artifacts。** 還沒有指令能輸出它們（`-G` 是 #181），所以 debug 版有測試開關 `RUSH_TEST_LIGHTHOUSE_ARTIFACTS=<檔案>`：收集全部不需 trace 的 artifacts，並把 artifacts 寫到該檔案；release 版沒有。`tests/lighthouse_navigation` 用它對固定頁面執行，再以 `lighthouse-fixtures.py compare-artifacts` 和 `official/runs/*/artifacts`、`official/gatherers/*/artifacts` 比對。不比每次執行會變的部分：各種 id 的值（`lhId`、`scriptId`、`styleSheetId`、`requestId`、`frameId`、backend node id、execution context id；鍵仍要在）、時間戳、port、Chrome 修訂版號，以及官方自己的 Puppeteer 程式（`pptr:`）。元素位置同樣容許 2 px。樣式表、CSS 規則、主控台訊息、`InspectorIssues` 與 `JsUsage` 不比順序；機器忙碌造成的警告（清除快取或儲存資料逾時、機器太慢）不比。

**和官方不同，但不影響結果：**

- 只跑這 9 項時不開 `Debugger`。官方一律開，用它取得非同步的呼叫堆疊，這 9 項沒有用到。
- `DOM.getDocument` 只要最上層。官方要整棵樹，但只是為了讓之後的路徑查詢能用。DOM 太深（約 1,500 層）時 Chrome 回不了整棵樹，官方的 `crawlable-anchors`、`link-text` 因此是 `error`；rush 有結果。
- 收集完不再清除一次儲存資料：暫存設定檔會整個刪除。
- 頁面不停送出大量 `console` 訊息時，官方可能處理不完或用盡記憶體，沒有報告；rush 仍會產生報告，但訊息太多時，後面的 artifacts 可能失敗（`PAGE_HUNG`，exit 1）。
- 紀錄在執行結束時一次寫到 stderr，不是逐行即時顯示。
- `Page.navigate` 的回應最多等到 `--max-wait-for-load`；官方沒有期限。伺服器收下連線卻一直不回應時，rush 約 90 秒後給 `NO_FCP` 的報告；官方實測 453 秒後以未處理的例外結束，沒有報告。

**比對。** `scripts/lighthouse-fixtures.py` 用官方版對固定頁面錄下只選這 9 項的完整報告（`official/navigation/`），測試用真的 Chrome（headless）執行 rush 再比整份報告。測試的伺服器用任意的 port，比對前換成錄製時的 port。不比時間、版本字串、`benchmarkIndex`、截圖的內容與 `errorStack`（JavaScript 的呼叫堆疊）；元素位置（`top`、`bottom`、`left`、`right`、`width`、`height`）容許差 2 px。

## 8. 安裝了官方版時

規則：**呼叫端的 `PATH` 上找不到任何 `lighthouse` 時，rush 自己回答**；找得到就執行它。唯一例外（[D12](#12-決定)）：找到的檔案是 Node script（shebang 指向 `node`），但缺少它需要的 `node` 時，rush 自己回答，並在 stderr 說明。`node` 版本太舊不處理，照樣執行官方版。編譯好的同名程式不適用這個例外。

和 `gh`／`glab`（[#156](https://github.com/chrischeng-c4/rush/pull/156)，[daemon](../daemon.md)）不同：那裡標準目錄中的非 script 視為原版並由 rush 接手。`lighthouse` 不能這樣做，因為官方版是 Node script，而同名的其他程式（例如 Sigma Prime 的 Ethereum consensus client `lighthouse`）是編譯好的執行檔，接手會執行完全不同的東西。

- `PATH` 是該命令的 `PATH`（含 `PATH=... lighthouse`）。含 `/` 的呼叫照路徑執行。
- 專案的 `node_modules/.bin/lighthouse` 只要在 `PATH` 上就用它。
- `RUSH_EXTERNAL=1` 而找不到時：說明原因、exit 127（同 [026 3.6](026-gh-glab-native.md)）。
- 環境變數形式的 `RUSH_EXTERNAL`（啟動時就關閉內建工具）同樣適用：`=1` 時說明原因、exit 127；`RUSH_EXTERNAL=0` 仍由 rush 回答。
- 找到官方版時，版本與結果由它決定（可能不是 13.9.1）。rush 原生的 LHR 在 `environment.credits` 有 `rush-native`（值是 rush 版本），`lighthouseVersion` 仍是 13.9.1（[D11](#12-決定)）。
- `npx lighthouse` 不處理（[D5](#12-決定)）。
- 不經 rush shell 直接啟動 `lighthouse` 的程式（含 `env`、`command`、`timeout`、`xargs`、`nohup`、`exec` 之後的 `lighthouse`，交給 zsh 執行的整條命令，以及其他程式用 `Command::new("lighthouse")` 之類的直接啟動）需要 shim，列在最後的 sub-issue。

## 9. 安全

- 受測頁面是不可信的內容。rush 只把它當資料：不執行它回傳的字串、輸出到終端機時清理控制字元、檔名不由頁面內容決定。
- `--extra-headers` 可能含 cookie 或 token：不寫入 stats、trace、debug log。檔案內容不是物件（列表、字串）時也遮蔽。LHR 與 HTML 報告比照官方遮蔽標頭的值（`core/runner.js`）；`--save-assets`、`-G` 的 artifacts 可能含原值，比照官方寫出。
- `--chrome-flags` 中的 `--renderer-cmd-prefix`、`--utility-cmd-prefix`、`--gpu-launcher` 等能執行任意程式，會繞過 agent guard。原生版拒絕這類旗標（列入刻意差異）。清單對照 Chromium 159.0.8154.110 的原始碼與已安裝的 Chrome 執行檔內的旗標名稱：

  | 旗標 | 原因 |
  |---|---|
  | 名稱以 `-cmd-prefix` 結尾（`renderer`、`utility`；Linux 另有 `zygote`）、`gpu-launcher`、`browser-subprocess-path` | 用指定的程式啟動子行程 |
  | `type` | 行程不再是瀏覽器；`--type=relauncher` 會啟動別的程式 |
  | `native-messaging-connect-host`、`-extension`、`-id` | 啟動時執行 native messaging 程式 |
  | `clear-key-cdm-path-for-testing`、`translate-kit-binary-path` | 載入指定的函式庫 |
  | `user-data-dir`、`profile-directory` | 會離開暫存設定檔（後者的值可含 `..`） |
  | `remote-debugging-` 開頭 | 會改變 rush 使用的 pipe，或開本機 port |

  檢查的是拆解後、實際要傳給 Chrome 的旗標。這是已知清單，不保證涵蓋未來的 Chrome；更換對照的 Chrome 版本時要重查。
- 不送任何資料到 Google：沒有錯誤回報，不詢問，`--enable-error-reporting` 接受但忽略；不讀寫 `~/.config/configstore/lighthouse.json`。

## 10. 比對方法

分兩層，把「算得對不對」和「量得一不一樣」分開。

**測試規則（因為預設開視窗）。**

- 自動測試、CI 與比對腳本啟動真的 Chrome 時一律明確傳 `--chrome-flags=--headless`。測試的共用輔助函式在啟動前檢查 argv，沒有就讓測試失敗。測試程式不得在桌面開視窗。
- 「沒有指定時不加 `--headless`」用假的 Chrome 檢查：`CHROME_PATH` 指向只記錄 argv 的程式，清掉 `HEADLESS`，確認 argv 沒有 `--headless`；再分別確認指定旗標與設定 `HEADLESS` 時有。
- 需要真視窗才能確認的行為，執行前先取得維護者同意。
- 在 rush 會載入頁面之前，debug 版可用 `RUSH_TEST_LIGHTHOUSE_LAUNCH=<毫秒>` 讓 rush 只啟動 Chrome、讀出版本、清理後結束；加上 `,hold` 時停在連線後，用來測訊號；`,panic` 測 panic。release 版沒有這段。測試在 `tests/lighthouse_chrome.rs`。

**A. 同一份 artifacts（主要）。** 用官方 `-G` 對固定頁面收集一次，commit 到 `tests/fixtures/lighthouse/`（檢查不含本機路徑與個人資料）。rush `-A` 讀同一份，比較 LHR：分數、`scoreDisplayMode`、`numericValue`（相對誤差 ≤0.1%）、`details`、`displayValue`，以及類別分數、`runtimeError`、`runWarnings` 與 `configSettings`。排除時間戳、執行耗時、路徑（`configSettings` 排除 `auditMode`、`gatherMode`、`output`、`precomputedLanternData`、`precomputedLanternDataPath`、`lanternDataOutputPath`）。`channel` 要比：官方 CLI 固定是 `cli`。這一層不需要 Chrome 與 Node，CI 可跑。

只比部分 audit 時用 `compare --only-audits=<清單>`：只比清單中的 audit；類別只比清單中的 `auditRefs`（含權重與群組），不比類別分數，因為兩邊的項目不同。`onlyAudits`、`onlyCategories`、`skipAudits` 也不比。清單中的 audit 必須兩邊都有，否則失敗。

官方在 `-A` 時會檢查 artifacts 的設定和這次的設定相同（含 `onlyAudits`），不同就報錯。固定資料是完整收集的，所以部分比對前，測試在暫存複本把 `settings.onlyAudits` 改成同一份清單。

**B. 端到端（發布前）。** 固定的本機頁面與本機伺服器，雙方都用 `--chrome-flags=--headless`；Lighthouse 13.9.1 與固定版本的 Chrome for Testing；同一台機器、交錯執行各 5 次、比中位數。要在閒置的機器上量：負載高時，官方版和自己比也會超出 TBT 的容許值。

| 項目 | 容許誤差（提議） |
|---|---|
| accessibility、best-practices、SEO 各項與分數 | 完全相同 |
| FCP、LCP、Speed Index | ±5% 或 ±100 ms 取大者 |
| TBT | ±50 ms |
| CLS | ±0.01 |
| performance 分數 | ±0.03 |

實測的官方版自身波動（Chrome 159.0.8154.110、macOS 27.2、本機測試頁、headless）：

| | 次數 | performance | FCP | LCP | TBT | CLS | SI |
|---|---|---|---|---|---|---|---|
| simulate | 5 | 0.77–0.78 | 2289–2295 | 3676–3679 | 400 | 0–0.0045 | 2289–2295 |
| devtools | 3 | 0.81 | 2813–2855 | 4054–4089 | 0 | 0.0045 | 3467–3498 |

simulate 單次約 6–7 秒。這是小型本機頁面，真實網站波動大很多。

固定頁面至少涵蓋：render-blocking CSS／JS、長任務、版面位移、大圖、無障礙錯誤、SEO 缺項、重導、404、iframe、HTTPS 以外的情況。

固定頁面、官方結果、覆蓋表與比對腳本在 [`tests/fixtures/lighthouse/`](../../tests/fixtures/lighthouse/README.md)，重錄方式寫在該處。覆蓋表每一項只有一個負責的 sub-issue。

[weave#117](https://github.com/chrischeng-c4/weave/issues/117) 的需求：release 版、headless、暫存設定檔、固定的命令／旗標／JSON 欄位；accessibility、SEO、best-practices 可讓檢查失敗，performance 只記錄（提議中）。第 13 節的順序讓這三類在效能工作之前可用。

## 11. 刻意的差異

- 不做錯誤回報與詢問（第 9 節）。
- 拒絕能執行任意程式的 Chrome 旗標，以及覆寫 `--user-data-dir`（第 6、9 節）。
- 其他拒絕的 Chrome 旗標見第 9 節的表。
- `--chrome-flags` 中只有一個 `-` 的旗標（`-headless`）與名稱含 `.` 的旗標：exit 1 並說明。官方把前者拆成單一字母，後者變成 `[object Object]`，Chrome 都不認得，結果是旗標悄悄失效。
- `--chrome-flags` 中重複的旗標，後面的值是 `1` 時照樣用逗號接起來（`--a=1 --a=1` 是 `--a=1,1`）。官方的 yargs-parser 把這個 `1` 當成計數，得到 `--a=2`。
- 不掃描 LaunchServices 找 Chrome（第 6.1 節）；裝在其他位置時用 `CHROME_PATH`。
- Crashpad 資料庫與 Chrome 的 socket 目錄放在暫存目錄，並停用 `MacAppCodeSignClone`（第 6.2 節）。
- `.js` 設定檔與 `--plugins`：exit 1 並說明（D2）。
- `--port` 非 0、非本機 `--hostname`：exit 1 並說明（D4）。
- `--debug-navigation` 與設定檔的 `debugNavigation`（任何 truthy 值，例如 `1`、`"false"`）：exit 1 並說明（D13）。
- `--help` 輸出到終端機時固定用官方 80 欄的排版，不依實際寬度換行。輸出到管線時與官方相同（不換行）。
- `.json` 設定檔目前只支援 `extends: "lighthouse:default"` 與 `settings`；其他鍵 exit 1 並說明。沒有 `extends` 的設定檔也 exit 1。
- 下列旗標給了兩次時 exit 1 並說明（官方把它們當陣列，之後才出錯或忽略其中一個值）：`--cli-flags-path`、`--config-path`、`--preset`、`--form-factor`（官方在解析階段就報錯的情況，訊息相同）、`--throttling-method`、`--max-wait-for-load`、`--additional-trace-categories`、`--port`、`--hostname`、`--extra-headers`、`--precomputed-lantern-data-path`、`--lantern-data-output-path`。
- `--no-hostname` 當作非本機主機拒絕。
- 讀不到或解析不了 `--config-path`、`--extra-headers` 時的錯誤文字與官方不同；`--extra-headers` 的內容不出現在錯誤訊息。
- LHR 的 `environment.credits` 多一筆 `rush-native`（D11）。
- 紀錄訊息的文字與時間格式不保證逐字相同；`Runtime error encountered:` 那一行與結束狀態要相同。

## 12. 決定

維護者於 2026-12-21 決定。「官方版」指 npm 安裝的 `lighthouse`。

| | 問題 | 決定 | 理由 |
|---|---|---|---|
| D1 | 語言 | 英文與繁體中文。其他語言產生英文報告，`runWarnings` 說明 | 全部語系多約 2.5 MB |
| D2 | `.js` 設定檔與 `--plugins` | 不支援，exit 1 並說明；`.json` 設定照常 | 需要在 rush 內嵌 JavaScript 引擎 |
| D3 | 瀏覽器視窗 | 和官方一樣，預設開視窗；headless 用 `--chrome-flags=--headless` | 維護者選擇與官方一致（原建議是預設 headless） |
| D4 | `--port`、`--hostname` | `--port=0` 與本機 `--hostname` 照常；非 0 埠或非本機主機 exit 1 並說明 | rush 用 pipe；忽略參數會讓結果悄悄不同 |
| D5 | `npx lighthouse` | 不處理 | 有 `npx` 就有 Node |
| D6 | agentic-browsing | 做，排最後 | 13.9.1 預設開啟 |
| D7 | 執行檔增加上限 | +4 MB | 估計 +2–3 MB，需要餘裕 |
| D8 | artifacts（`-G`／`-A`／`--save-assets`） | 與 13.9.1 雙向互通 | 主要的比對方法需要讀官方資料 |
| D9 | 對照版本 | 固定 13.9.1 到第 13 節全部完成，之後每半年檢查 | 目標不移動 |
| D10 | HTML 報告 | 內嵌官方的報告程式 | 畫面與官方相同 |
| D11 | 標示原生結果 | LHR 的 `environment.credits` 加 `rush-native` | 分數差異要能追溯是哪個實作 |
| D12 | 有官方版但缺 `node` 或版本太舊 | 缺 `node` 時由 rush 回答；太舊不處理 | 判斷版本要多執行一次 `node` |
| D13 | `--debug-navigation` | 不支援，exit 1 並說明 | 需要人操作瀏覽器 console |

平台只支援 macOS；Linux 不提供原生版（比照 [026 11.4](026-gh-glab-native.md)）。

## 13. 實作項目

工作項目、驗收條件與進度以 epic [#162](https://github.com/chrischeng-c4/rush/issues/162) 的 sub-issue 為準。全部類別完成前，rush 只回答支援範圍內的要求（例如 `--only-categories=seo,accessibility`）；其他要求說明缺哪些類別並 exit 非 0，不輸出部分結果冒充完整報告。

| # | 項目 | 依賴 | 驗收條件 |
|---|---|---|---|
| 0 | 為現有相依（`ring`、`libc`）補 `THIRD_PARTY_NOTICES`（獨立先行，[#167](https://github.com/chrischeng-c4/rush/issues/167)） | — | 授權全文在 repo 與 release；`rush --licenses` 可讀 |
| 1 | 覆蓋表與 fixture：固定頁面、官方結果、比對腳本 | — | 覆蓋表列出全部旗標、audit、artifact 與**負責的子項**，漏項或沒有負責者時測試失敗；fixture 不含本機路徑；重錄腳本先檢查版本 |
| 2 | 命令列、設定解析、路由（第 2、8 節），含 `--debug-navigation`、`--port`、`--hostname` | 1 | 旗標、錯誤訊息、`--list-*`、結束狀態與固定結果相同；`PATH` 上有 `lighthouse` 時執行它，Node script 缺 `node` 時例外；`true` 的啟動 CPU 無可量測增加 |
| 3 | Chrome 啟動、CDP pipe、清理（第 6 節） | 2 | 成功、失敗、逾時、SIGINT（130）、SIGTERM（143）後沒有殘留行程與目錄；只用暫存設定檔；危險旗標被拒絕；假的 Chrome 確認未指定時不加 `--headless`、指定旗標或 `HEADLESS` 時有；真的 Chrome 測試一律 headless、不開視窗；沒有畫面時的行為經實測記錄且不卡住 |
| 4 | 導覽、不需 trace 的 gatherer、json／csv、ICU、讀官方 artifacts（`-A`）、第三方分類（PSL）、壓縮資料機制、聲明、繁體中文、`rush-native` 標示 | 3 | SEO 的 9 項（`document-title`、`image-alt` 除外）在 A、B 層相同；zlib 資料與來源雜湊相符 |
| 5 | axe-core 與 accessibility；MPL 義務 | 4 | accessibility 各項與分數在 A、B 層相同；SEO 的 `document-title`、`image-alt` 與 SEO 類別分數也相同；release 含原始碼 tarball 與聲明 |
| 6 | Trace 擷取與串流、`Scripts`、`SourceMaps` | 4 | artifacts 與官方同一頁面的內容相符；大型 trace 有記憶體上限 |
| 7 | best-practices | 6 | 各項與分數在 A、B 層相同；可供 weave#117 使用 |
| 8 | HTML 報告 | 4 | 同一 LHR 產生的報告與官方相同（排除版本字串）；headless 瀏覽器開啟無 console 錯誤 |
| 9 | Trace 分析、觀測指標、CLS、計分（`devtools`、`provided`） | 6 | A 層指標與官方相同；B 層在誤差內 |
| 10 | Speed Index 與截圖類 audit | 9 | 同上 |
| 11 | Lantern（`simulate`）、`--precomputed-lantern-data-path`、`--lantern-data-output-path` | 9、10 | A 層各指標誤差 ≤0.1%；B 層在誤差內；兩個旗標與官方互通 |
| 12 | insights 與其餘 performance audit（可再拆） | 9、11 | 全部 performance audit 在 A 層相同 |
| 13 | `-G`／`--save-assets`、多 URL、`--view` | 6 | 官方與 rush 的 artifacts 可互讀 |
| 14 | agentic-browsing（含 axe 的可及性樹與 CLS） | 5、9 | 該類各項相同 |
| 15 | shim、大小與啟動成本驗收、文件 | 全部 | 增加量在 +4 MB 內；沒有 Node 的機器上 `lighthouse <url>` 產生三種報告 |

**非效能類別能不能先交付：** accessibility 與 SEO 在項目 5 之後可以，它們的 audit 都不需要 trace。SEO 的 `document-title` 與 `image-alt` 由 axe-core 計算，所以項目 4 只交付 SEO 的其他 9 項；在項目 5 之前，整個 SEO 類別仍算未支援。best-practices 不行，`errors-in-console`、`deprecations`、`geolocation-on-start`、`notification-on-start`、`valid-source-maps`、`baseline` 要先有項目 6。項目 6 只做擷取與 script 對應，不需要效能分析，所以 weave#117 需要的三類仍能在效能工作之前完成（項目 1–7）。

## 14. 風險

| 風險 | 影響 | 因應 |
|---|---|---|
| Lantern 與 trace 分析無法逐值相同 | 分數和官方不同，使用者不信任 | 用同一份 artifacts 比對中間結果（相依圖、節點時間），不只比最終值 |
| 上游約每幾週發版，Chrome 更新改變 trace 事件 | 固定版本很快落後；新 Chrome 可能讓 audit 失效 | 固定版本；B 層記錄 Chrome 版本；失效時回報 audit `error`，不給假分數 |
| agentic-browsing 的結果隨 Chrome 主版本改變（WebMCP API 仍在搬移） | 固定 Lighthouse 版本（D9）擋不住這個差異 | 比對時一併固定 Chrome 版本；LHR 已記錄 Chrome 版本 |
| 範圍大（約 30,000 行），與 #122 同時進行（2026-12-21 決定） | 與 `gh`／`glab` 分攤審查與整合的時間；長期維護成本高。收益只有「不必裝 Node」，CPU 節省不是依據 | 項目 4–7 先交付非效能的部分，之後可重新評估順序 |
| 解析不可信頁面的大型資料 | panic、記憶體暴增 | 上限、串流、`catch_unwind` |
| 授權遺漏 | 散布不合規 | 項目 0 先補現有缺口，項目 4、5 加入 Lighthouse 與 axe 的聲明 |

## 附錄 A：audit 清單

預設設定的 163 個。官方 `--list-all-audits` 與[覆蓋表](../../tests/fixtures/lighthouse/coverage.tsv)有 167 個：另外 4 個是預設設定不跑的 `autocomplete`、`insights/slow-css-selector-insight`、`oopif-iframe-test-audit`、`predictive-perf`。導覽模式的 LHR 有 162 個，少的是只在 timespan 模式跑的 `interaction-to-next-paint`。分類欄：P performance、A accessibility、B best-practices、S seo、G agentic-browsing。「trace」類中的 `insights/*` 與 Lantern 指標依第 5 節。

| 類別 | 數量 | 做法 |
|---|---|---|
| 純計算 | 16 | Rust 改寫 |
| 手動 | 11 | 靜態文字 |
| 頁面 JS | 19 | 沿用官方頁面 JS，Rust 判定 |
| trace | 49 | Rust 改寫（含 trace 處理；Lantern 與 insight 也在此類） |
| axe | 68 | 原版 axe-core，Rust 包裝 |
| 合計 | 163 | |

### A.1 純計算（16）：Rust 改寫

| audit（`core/audits/`） | 分類 |
|---|---|
| `agentic/llms-txt` | G |
| `bf-cache` | P |
| `byte-efficiency/total-byte-weight` | P |
| `clickjacking-mitigation` | B |
| `dobetterweb/inspector-issues` | B |
| `has-hsts` | B |
| `is-on-https` | B |
| `network-requests` | P |
| `network-rtt` | P |
| `network-server-latency` | P |
| `origin-isolation` | B |
| `redirects-http` | B |
| `resource-summary` | P |
| `seo/http-status-code` | S |
| `seo/robots-txt` | S |
| `third-party-cookies` | B |

### A.2 手動（11）：靜態文字

| audit（`core/audits/`） | 分類 |
|---|---|
| `accessibility/manual/custom-controls-labels` | A |
| `accessibility/manual/custom-controls-roles` | A |
| `accessibility/manual/focus-traps` | A |
| `accessibility/manual/focusable-controls` | A |
| `accessibility/manual/interactive-element-affordance` | A |
| `accessibility/manual/logical-tab-order` | A |
| `accessibility/manual/managed-focus` | A |
| `accessibility/manual/offscreen-content-hidden` | A |
| `accessibility/manual/use-landmarks` | A |
| `accessibility/manual/visual-order-follows-dom` | A |
| `seo/manual/structured-data` | S |

### A.3 頁面 JS（19）：沿用官方頁面 JS，Rust 判定

| audit（`core/audits/`） | 分類 |
|---|---|
| `agentic/ard-schema` | G |
| `csp-xss` | B |
| `dobetterweb/charset` | B |
| `dobetterweb/doctype` | B |
| `dobetterweb/js-libraries` | B |
| `dobetterweb/paste-preventing-inputs` | B |
| `image-aspect-ratio` | B |
| `image-size-responsive` | B |
| `seo/canonical` | S |
| `seo/crawlable-anchors` | S |
| `seo/hreflang` | S |
| `seo/is-crawlable` | S |
| `seo/link-text` | S |
| `seo/meta-description` | S |
| `trusted-types-xss` | B |
| `unsized-images` | P |
| `webmcp-form-coverage` | G |
| `webmcp-registered-tools` | G |
| `webmcp-schema-validity` | G |

### A.4 trace（49）：Rust 改寫（含 trace 處理；Lantern 與 insight 也在此類）

| audit（`core/audits/`） | 分類 |
|---|---|
| `baseline` | B |
| `bootup-time` | P |
| `byte-efficiency/unminified-css` | P |
| `byte-efficiency/unminified-javascript` | P |
| `byte-efficiency/unused-css-rules` | P |
| `byte-efficiency/unused-javascript` | P |
| `deprecations` | B |
| `diagnostics` | P |
| `dobetterweb/geolocation-on-start` | B |
| `dobetterweb/notification-on-start` | B |
| `errors-in-console` | B |
| `final-screenshot` | P |
| `insights/cache-insight` | P |
| `insights/cls-culprits-insight` | P |
| `insights/document-latency-insight` | P |
| `insights/dom-size-insight` | P |
| `insights/duplicated-javascript-insight` | P |
| `insights/font-display-insight` | P |
| `insights/forced-reflow-insight` | P |
| `insights/image-delivery-insight` | P |
| `insights/inp-breakdown-insight` | P |
| `insights/lcp-breakdown-insight` | P |
| `insights/lcp-discovery-insight` | P |
| `insights/legacy-javascript-insight` | P |
| `insights/modern-http-insight` | P |
| `insights/network-dependency-tree-insight` | P |
| `insights/render-blocking-insight` | P |
| `insights/third-parties-insight` | P |
| `insights/viewport-insight` | P |
| `layout-shifts` | P |
| `long-tasks` | P |
| `main-thread-tasks` | P |
| `mainthread-work-breakdown` | P |
| `metrics` | P |
| `metrics/cumulative-layout-shift` | PG |
| `metrics/first-contentful-paint` | P |
| `metrics/interaction-to-next-paint` | P |
| `metrics/interactive` | P |
| `metrics/largest-contentful-paint` | P |
| `metrics/max-potential-fid` | P |
| `metrics/speed-index` | P |
| `metrics/total-blocking-time` | P |
| `non-composited-animations` | P |
| `redirects` | P |
| `screenshot-thumbnails` | P |
| `script-treemap-data` | P |
| `server-response-time` | P |
| `user-timings` | P |
| `valid-source-maps` | B |

### A.5 axe（68）：原版 axe-core，Rust 包裝

| audit（`core/audits/`） | 分類 |
|---|---|
| `accessibility/accesskeys` | A |
| `accessibility/aria-allowed-attr` | A |
| `accessibility/aria-allowed-role` | A |
| `accessibility/aria-command-name` | A |
| `accessibility/aria-conditional-attr` | A |
| `accessibility/aria-deprecated-role` | A |
| `accessibility/aria-dialog-name` | A |
| `accessibility/aria-hidden-body` | A |
| `accessibility/aria-hidden-focus` | A |
| `accessibility/aria-input-field-name` | A |
| `accessibility/aria-meter-name` | A |
| `accessibility/aria-progressbar-name` | A |
| `accessibility/aria-prohibited-attr` | A |
| `accessibility/aria-required-attr` | A |
| `accessibility/aria-required-children` | A |
| `accessibility/aria-required-parent` | A |
| `accessibility/aria-roles` | A |
| `accessibility/aria-text` | A |
| `accessibility/aria-toggle-field-name` | A |
| `accessibility/aria-tooltip-name` | A |
| `accessibility/aria-treeitem-name` | A |
| `accessibility/aria-valid-attr` | A |
| `accessibility/aria-valid-attr-value` | A |
| `accessibility/autocomplete-valid` | A |
| `accessibility/button-name` | A |
| `accessibility/bypass` | A |
| `accessibility/color-contrast` | A |
| `accessibility/definition-list` | A |
| `accessibility/dlitem` | A |
| `accessibility/document-title` | AS |
| `accessibility/duplicate-id-aria` | A |
| `accessibility/empty-heading` | A |
| `accessibility/form-field-multiple-labels` | A |
| `accessibility/frame-title` | A |
| `accessibility/frame-title-unique` | A |
| `accessibility/heading-order` | A |
| `accessibility/html-has-lang` | A |
| `accessibility/html-lang-valid` | A |
| `accessibility/html-xml-lang-mismatch` | A |
| `accessibility/identical-links-same-purpose` | A |
| `accessibility/image-alt` | AS |
| `accessibility/image-redundant-alt` | A |
| `accessibility/input-button-name` | A |
| `accessibility/input-image-alt` | A |
| `accessibility/label` | A |
| `accessibility/label-content-name-mismatch` | A |
| `accessibility/landmark-one-main` | A |
| `accessibility/link-in-text-block` | A |
| `accessibility/link-name` | A |
| `accessibility/list` | A |
| `accessibility/listitem` | A |
| `accessibility/meta-refresh` | A |
| `accessibility/meta-viewport` | A |
| `accessibility/object-alt` | A |
| `accessibility/presentation-role-conflict` | A |
| `accessibility/select-name` | A |
| `accessibility/skip-link` | A |
| `accessibility/svg-img-alt` | A |
| `accessibility/tabindex` | A |
| `accessibility/table-duplicate-name` | A |
| `accessibility/table-fake-caption` | A |
| `accessibility/target-size` | A |
| `accessibility/td-has-header` | A |
| `accessibility/td-headers-attr` | A |
| `accessibility/th-has-data-cells` | A |
| `accessibility/valid-lang` | A |
| `accessibility/video-caption` | A |
| `agentic/agent-accessibility-tree` | G |

## 附錄 B：artifact 清單

29 個（`core/gather/gatherers/`）。「需 trace」含經由相依取得的。

| artifact | gatherer | 相依 | 執行頁面 JS | 需 trace | 備註 |
|---|---|---|---|---|---|
| DevtoolsLog | `devtools-log` | — | 否 | 否 |  |
| Trace | `trace` | — | 否 | 是 | CDP Tracing |
| RobotsTxt | `seo/robots-txt` | — | 否 | 否 |  |
| WebMCP | `webmcp` | — | 是 | 否 |  |
| WebMcpSchemaIssues | `webmcp-schema` | — | 是 | 否 |  |
| LlmsTxt | `agentic/llms-txt` | — | 否 | 否 |  |
| AgentResourceDiscovery | `agentic/ard` | RobotsTxt | 是 | 否 |  |
| Accessibility | `accessibility` | — | 是 | 否 | 執行 axe-core |
| AnchorElements | `anchor-elements` | — | 是 | 否 |  |
| ConsoleMessages | `console-messages` | — | 否 | 否 |  |
| CSSUsage | `css-usage` | — | 是 | 否 | 頁面 JS 只用來觸發重排 |
| Doctype | `dobetterweb/doctype` | — | 是 | 否 |  |
| Inputs | `inputs` | — | 是 | 否 |  |
| IFrameElements | `iframe-elements` | — | 是 | 否 |  |
| ImageElements | `image-elements` | — | 是 | 否 |  |
| InspectorIssues | `inspector-issues` | DevtoolsLog | 否 | 否 |  |
| JsUsage | `js-usage` | — | 否 | 否 |  |
| LinkElements | `link-elements` | DevtoolsLog | 是 | 否 |  |
| MainDocumentContent | `main-document-content` | DevtoolsLog | 否 | 否 |  |
| MetaElements | `meta-elements` | — | 是 | 否 |  |
| NetworkUserAgent | `network-user-agent` | DevtoolsLog | 否 | 否 |  |
| Scripts | `scripts` | Trace | 否 | 是 |  |
| SourceMaps | `source-maps` | Scripts | 否 | 是 |  |
| Stacks | `stacks` | — | 是 | 否 |  |
| Stylesheets | `stylesheets` | — | 是 | 否 | 頁面 JS 只用來觸發重排 |
| TraceElements | `trace-elements` | Trace、SourceMaps | 是 | 是 |  |
| ViewportDimensions | `viewport-dimensions` | — | 是 | 否 |  |
| FullPageScreenshot | `full-page-screenshot` | — | 是 | 否 | 改變視窗大小後截圖 |
| BFCacheFailures | `bf-cache-failures` | DevtoolsLog | 否 | 否 | 主動導覽：`chrome://terms` 再返回 |

audit 的 `requiredArtifacts` 另會用到 base artifacts（`core/gather/base-artifacts.js`）：`URL`、`GatherContext`、`HostDPR`、`HostUserAgent`、`HostProduct`、`HostFormFactor`、`BenchmarkIndex`、`settings`、`fetchTime`、`Timing`、`LighthouseRunWarnings`、`PageLoadError`。它們由執行環境直接提供，不影響分類。
