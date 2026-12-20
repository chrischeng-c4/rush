# 027 內建 Lighthouse CLI

**版本 1.0 · 2026-12-20 · P0**　GitHub epic [#162](https://github.com/chrischeng-c4/rush/issues/162) · 本文件 [#163](https://github.com/chrischeng-c4/rush/issues/163) · [索引](README.md)

本文件是規格與設計。尚未實作任何部分。工作進度只記在 GitHub。

## 結論

- 2026-12-20 維護者決定：完整版（含效能分數）、內建在 `rush` 執行檔、沒有 Node.js 也能用。這是「不重寫整套 CLI」的例外，與 `gws`、`gh`／`glab` 相同。rush 不附帶瀏覽器。
- 對照版本固定為 [Lighthouse 13.9.1](https://github.com/GoogleChrome/lighthouse/tree/v13.9.1)（commit `9f38e86`，當日 npm 的 `latest`）。以下原始碼路徑都相對於它。
- 預設設定有 163 個 audit、29 個 artifact。68 個靠 axe-core（注入原版即可），43 個靠 trace（最難）。
- 估計 25,000–35,000 行 Rust（不含測試），執行檔增加 2–3 MB（目前 4,312,640 bytes）。兩者都是估計。
- 最大風險：模擬節流（Lantern）與 trace 分析要逐值相同；上游每幾週發版；Chrome 更新會改變結果。
- 需要維護者決定的事項見[第 12 節](#12-需要維護者決定)。

## 1. 範圍

「完整」指官方 13.9.1 的 `lighthouse` 指令：第 2 節的旗標、json／html／csv 輸出、結束狀態，以及預設設定加 `--preset`（`perf`、`experimental`、`desktop`）能執行到的全部 audit。

不在範圍內：Node 函式庫介面（`import lighthouse`）、user flow（timespan、snapshot，CLI 沒有入口）、flow report、treemap／trace viewer 網站、錯誤回報（Sentry）。

做不到逐字相同的部分：JavaScript 的自訂設定與 plugin（[D2](#12-需要維護者決定)）。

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
- 多個 URL 不能搭配 `-G`／`-A`，`--output-path` 必須是既有資料夾。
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
| 1 | `runtimeError`（HTTP 404、連不上等）。**報告照樣輸出**，之後 stderr 印 `Runtime error encountered: …` | 實測 |
| 1 | 連不上 Chrome（`Unable to connect to Chrome`） | 原始碼 |
| 67 | 連接 Chrome 時 protocol timeout | 原始碼 |
| 130 | SIGINT；Chrome 與暫存設定檔有清掉 | 實測 |

SIGTERM 的狀態未實測。批次執行時回傳第一個錯誤的狀態。

`CHROME_PATH` 指向不存在的路徑時，官方改用偵測到的 Chrome 並 exit 0（實測）。

## 3. audit 與 gatherer

預設設定見 [`core/config/default-config.js`](https://github.com/GoogleChrome/lighthouse/blob/v13.9.1/core/config/default-config.js)。完整清單與逐項做法在[附錄 A](#附錄-aaudit-清單)，artifact 在[附錄 B](#附錄-bartifact-清單)。分類依序判定：需要 axe-core → 需要 trace → 需要在頁面執行 JS → 純計算（只用 CDP 事件與回應）。沒有任何 artifact 的是手動項目。navigation 模式的 LHR 有 162 項（`interaction-to-next-paint` 只用於 timespan）。

| 類別 | 權重（`default-config.js`） |
|---|---|
| performance（50 項） | FCP 10、LCP 25、TBT 30、CLS 25、Speed Index 10；其餘 0 |
| accessibility（77 項） | 各 axe 規則 1–10 |
| best-practices（21 項） | `is-on-https`、`deprecations`、`third-party-cookies` 各 5，其餘 0、1、3 |
| seo（11 項） | `is-crawlable` 4.04，其餘 1 |
| agentic-browsing（7 項） | 各 1 |

類別分數是有權重項目的加權平均，四捨五入到小數兩位；`notApplicable`、`informative`、`manual` 的權重當 0（`core/scoring.js`）。

`--list-all-audits` 另列 4 個預設不執行的：`autocomplete`（`experimental` preset）、`insights/slow-css-selector-insight`、`oopif-iframe-test-audit`、`predictive-perf`。

## 4. 授權

從上述版本安裝下來的套件中的授權檔確認。

| 來源 | 版本 | 授權 | 用法 | 條件 |
|---|---|---|---|---|
| Lighthouse（含 `dist/report`、樣板、語系、頁面函式） | 13.9.1 | Apache-2.0，沒有 NOTICE 檔 | 改寫與內嵌 | 附授權全文；保留著作權聲明；改過的檔案註明已修改 |
| `@paulirish/trace_engine`（Lantern、insights、trace 處理） | 0.0.72 | BSD-3-Clause（Chromium Authors） | 改寫 | 原始碼與二進位散布都附聲明 |
| Lighthouse 的 `core/lib/cdt`（取自 DevTools） | — | 檔頭沒有授權字樣；來源是 Chromium DevTools（推測 BSD-3-Clause） | 若改寫 | 移植前確認上游檔案 |
| [axe-core](https://github.com/dequelabs/axe-core/tree/v4.14.1) | 4.14.1 | **MPL-2.0**；另有 `LICENSE-3RD-PARTY.txt`（MIT 等） | 原檔內嵌 | 見 4.1 |
| Lighthouse 的 `third-party/axe/valid-langs.js` | — | MPL-2.0 | 改寫或原檔 | 改寫後該檔維持 MPL-2.0 |
| Lighthouse 的 `third-party/ard` | — | Apache-2.0 | 改寫 | 同 Apache-2.0 |
| `third-party-web`（第三方網站清單） | 0.30.0 | MIT | 內嵌 nostats 資料 | 附聲明 |
| `js-library-detector` | 6.7.0 | MIT | 原檔注入頁面 | 附聲明 |
| `lighthouse-stack-packs` | 1.12.3 | Apache-2.0 | 內嵌 | 同 Apache-2.0 |
| `speedline-core`、`image-ssim` | 1.5.0、0.2.0 | MIT | 改寫（Speed Index） | 附聲明 |
| `jpeg-js` | 0.4.4 | BSD-3-Clause | 改寫或改用系統解碼 | 改寫時附聲明 |
| `csp_evaluator` | 1.1.8 | Apache-2.0 | 改寫 | 同 Apache-2.0 |
| `robots-parser`、`http-link-header` | 3.0.1、1.1.4 | MIT | 改寫 | 附聲明 |
| `intl-messageformat`、`@formatjs/*` | 12.2.2、3.5.23 | BSD-3-Clause、MIT | 改寫 ICU 子集 | 附聲明 |
| web-features（`core/lib/baseline` 的資料） | 2026-12-03 的資料 | 上游 repo 是 Apache-2.0 | 內嵌 | 同 Apache-2.0 |
| web-vitals | — | 13.9.1 **沒有用到**（原始碼與相依都沒有） | — | — |

`chrome-launcher`（Apache-2.0）與 `puppeteer-core`（Apache-2.0）的工作由 rush 自己做，只參考行為。「Lighthouse」是 Google 的專案名稱，商標使用限制未查證。

做法：第一個引入第三方內容的 PR 建立 `THIRD_PARTY_NOTICES` 與各授權全文，隨原始碼與發行檔散布；`lighthouse --help` 不變，聲明另以 `rush --licenses` 或安裝檔附上（實作時定案）。移植的檔案在檔頭註明來源檔案、版本與原著作權行。

### 4.1 axe-core：注入原版或用 Rust 改寫

| | 注入原版 `axe.min.js` | 用 Rust 改寫 |
|---|---|---|
| 授權 | MPL-2.0 是逐檔 copyleft：rush 其他檔案維持 MIT。要保留檔頭、附 MPL-2.0 與第三方聲明、告訴使用者原始碼在哪裡取得（連到 v4.14.1 tag）。修改這個檔案就要公開修改 | 逐段移植仍是衍生作品，那些 Rust 檔必須用 MPL-2.0。只照規格獨立實作才不受限，實際上難以主張 |
| 大小 | 653,780 bytes；gzip 182,211 | 105 條規則與 DOM／ARIA／色彩對比邏輯；Rust 行數未估，程式碼增量可能比壓縮後的原檔大 |
| 結果 | 與官方相同（同一份程式、同一組設定） | 一定有差異，要逐規則追版本 |
| 執行 | 在頁面內跑 | 仍要在頁面取 DOM、樣式與版面，等於重做瀏覽器已提供的事 |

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

- 順序比照 `chrome-launcher` 1.2.3：`CHROME_PATH`，再來是已安裝的 Chrome Canary／Stable；找不到就錯誤、exit 1。偵測順序的細節由實作 issue 對照原始碼。
- 旗標比照 `chrome-launcher` 的 `DEFAULT_FLAGS`（停用擴充、同步、背景網路、元件更新，`--password-store=basic`、`--use-mock-keychain`、`--no-first-run` 等），再加 `--chrome-flags` 與 `--enable-features=DevToolsWebMCPSupport`。
- 官方預設開視窗；rush 的預設見 [D3](#12-需要維護者決定)。

### 6.2 暫存設定檔與清理

- 每次執行用 `mkdtemp` 建 `lighthouse.XXXXXXX`（0700），傳 `--user-data-dir`。rush **不接受** `--chrome-flags` 覆寫它，也不讀使用者的 Chrome 設定檔、cookie 或登入狀態。
- Chrome 放在自己的 process group。正常結束、錯誤、逾時、panic、SIGINT、SIGTERM、SIGHUP 都要終止整個 group 並刪除暫存目錄。
- rush 被 `SIGKILL` 時：用 pipe 連線，Chrome 讀到 EOF 會自行結束（推測，需實測）；殘留的暫存目錄由下次執行清理（只清自己建立、且紀錄的行程已不存在的）。

### 6.3 連線：pipe

| | `--remote-debugging-pipe` | WebSocket（`--remote-debugging-port`） |
|---|---|---|
| 需要 | `pipe(2)`、把 fd 3／4 交給子行程、以 NUL 分隔的 JSON。`libc` 就夠 | TCP、HTTP upgrade、frame 與 masking，要自己寫（rush 沒有 WebSocket 相依；系統 libcurl 是否支援未查證） |
| 安全 | 不開本機 port | 本機任何行程可連 |

**採用 pipe。** `--port`／`--hostname`（連到已開的 Chrome）見 [D4](#12-需要維護者決定)。

子 target（iframe、worker）用 `Target.setAutoAttach` 的 flatten session。用到的 domain：`Page`、`Network`、`Runtime`、`DOM`、`CSS`、`Debugger`、`Profiler`、`Tracing`、`IO`、`Emulation`、`Audits`、`Storage`、`Target`、`Log`、`Animation`、`Browser`、`DOMDebugger`、`WebMCP`。

### 6.4 逾時

`--max-wait-for-load` 預設 45,000 ms，FCP 30,000 ms，網路與 CPU 靜止各 1,000 ms（第 5.2 節）。每個 CDP 命令另有逾時（預設 30,000 ms，`core/gather/session.js`；個別 gatherer 會改），逾時回報 `PROTOCOL_TIMEOUT`，不得卡住。

## 7. 對 agent 路徑與執行檔的影響

- **啟動成本不變。** 只有命令名稱是 `lighthouse` 時才進入這個模組。不加靜態建構、不在啟動時解壓或配置；資料放唯讀段，用到才解壓。每個實作 PR 用 `true` 比較改動前後的啟動 CPU time。
- **相依：不新增 crate。** 解壓用現有的 `src/zlib_ffi.rs`（`dlopen` 系統 `libz`）。JSON 解析可重用 `src/jq.rs` 的型別或抽出共用（大型 trace 需要另寫串流解析）。JPEG 解碼見 5.5。
- **長時間執行在用戶端行程**，不經 daemon。
- **大小（估計）。** 改動前 release 版 4,312,640 bytes。

| 資料 | 原始 | gzip -9 |
|---|---|---|
| `axe.min.js` | 653,780 | 182,211 |
| `standalone.js` | 191,830 | 49,757 |
| 報告 CSS 與樣板 | 104,312 | 24,256 |
| `en-US.json`（Lighthouse） | 253,426 | 44,250 |
| third-party-web nostats | 107,902 | 23,355 |
| stack packs、library 偵測 | — | 約 32,500 |
| 其他（trace_engine 字串、baseline、頁面函式） | — | 約 40,000（估計） |

資料合計約 400 KB。全部 48 個語系檔合併約 2.5 MB（gzip）。程式碼估計 +1.5–2.5 MB。**合計 +2–3 MB**，只含 en-US。

- **程式量（估計）**：CLI 與設定 2,500、CDP 與 Chrome 2,000、gatherer 3,500、非 insight 的 audit 6,000、insight 4,000、trace 處理 5,000、Lantern 3,500、Speed Index 與影像 1,000、ICU 與語系 1,000、報告 1,500，約 30,000 行 Rust（範圍 25,000–35,000），測試另計。現有 `src/` 約 61,000 行。依據是官方 `core/` 約 45,000 行 JS 加上實際會用到的 trace_engine。

## 8. 安裝了官方版時

規則：**只有呼叫端的 `PATH` 上找不到任何 `lighthouse` 時，rush 才自己回答**；找得到就執行它。

和 `gh`／`glab`（[#156](https://github.com/chrischeng-c4/rush/pull/156)，[daemon](../daemon.md)）不同：那裡標準目錄中的非 script 視為原版並由 rush 接手。`lighthouse` 不能這樣做，因為官方版是 Node script，而同名的其他程式（例如 Sigma Prime 的 Ethereum consensus client `lighthouse`）是編譯好的執行檔，接手會執行完全不同的東西。

- `PATH` 是該命令的 `PATH`（含 `PATH=... lighthouse`）。含 `/` 的呼叫照路徑執行。
- 專案的 `node_modules/.bin/lighthouse` 只要在 `PATH` 上就用它。
- `RUSH_EXTERNAL=1` 而找不到時：說明原因、exit 127（同 [026 3.6](026-gh-glab-native.md)）。
- `npx lighthouse` 不處理（[D5](#12-需要維護者決定)）。
- 不經 rush shell 直接啟動 `lighthouse` 的程式需要 shim，列在最後的 sub-issue。

## 9. 安全

- 受測頁面是不可信的內容。rush 只把它當資料：不執行它回傳的字串、輸出到終端機時清理控制字元、檔名不由頁面內容決定。
- `--extra-headers` 可能含 cookie 或 token：不寫入 stats、trace、debug log。`--save-assets`、`-G` 與報告會含這些資料，比照官方寫出。
- `--chrome-flags` 中的 `--renderer-cmd-prefix`、`--utility-cmd-prefix`、`--gpu-launcher` 等能執行任意程式，會繞過 agent guard。原生版拒絕這類旗標（列入刻意差異）。清單由實作 issue 對照 Chrome 原始碼。
- 不送任何資料到 Google：沒有錯誤回報，不詢問，`--enable-error-reporting` 接受但忽略；不讀寫 `~/.config/configstore/lighthouse.json`。

## 10. 比對方法

分兩層，把「算得對不對」和「量得一不一樣」分開。

**A. 同一份 artifacts（主要）。** 用官方 `-G` 對固定頁面收集一次，commit 到 `tests/fixtures/lighthouse/`（檢查不含本機路徑與個人資料）。rush `-A` 讀同一份，比較 LHR：分數、`scoreDisplayMode`、`numericValue`（相對誤差 ≤0.1%）、`details`、`displayValue`。排除時間戳、執行耗時、路徑。這一層不需要 Chrome 與 Node，CI 可跑。

**B. 端到端（發布前）。** 固定的本機頁面與本機伺服器；Lighthouse 13.9.1 與固定版本的 Chrome for Testing；同一台機器、交錯執行各 5 次、比中位數。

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

[weave#117](https://github.com/chrischeng-c4/weave/issues/117) 的需求：release 版、headless、暫存設定檔、固定的命令／旗標／JSON 欄位；accessibility、SEO、best-practices 可讓檢查失敗，performance 只記錄（提議中）。所以里程碑順序讓這三類先可用。

## 11. 刻意的差異

- 不做錯誤回報與詢問（第 9 節）。
- 拒絕能執行任意程式的 Chrome 旗標，以及覆寫 `--user-data-dir`（第 6、9 節）。
- 紀錄訊息的文字與時間格式不保證逐字相同；`Runtime error encountered:` 那一行與結束狀態要相同。
- 依第 12 節的決定增加。

## 12. 需要維護者決定

| | 問題 | 選項 | 建議 |
|---|---|---|---|
| D1 | 語系（官方 48 個語系檔，`--list-locales` 列 82 個代碼） | A：en-US。B：en-US 與 zh-TW（約 +50 KB）。C：全部（約 +2.5 MB） | **B**。其他語系回報 `runWarnings` 並用 en-US；之後要「完整」再做 C |
| D2 | `.js` 設定檔與 `--plugins`（需要 JavaScript 引擎） | A：不支援，錯誤訊息指出原因，`.json` 設定照常。B：有 Node 與官方套件時交給官方。C：內嵌 JS 引擎 | **A**。B 在找得到官方版時本來就成立（第 8 節） |
| D3 | 預設是否 headless | A：預設 headless。B：比照官方開視窗 | **A**。agent 與 CI 不該開視窗；`--chrome-flags=--headless=false` 可開。數值可能因此不同 |
| D4 | `--port`、`--hostname` 連到已開的 Chrome | A：不支援，exit 1。B：支援（要寫 WebSocket，可能連到使用者登入中的 Chrome） | **A** |
| D5 | `npx lighthouse` | A：不處理。B：rush 攔截不帶版本的 `npx lighthouse` | **A**。有 `npx` 就有 Node；攔截要模擬 npx 的解析 |
| D6 | agentic-browsing 類別（含 WebMCP、`llms.txt`、ARD） | A：做，排最後。B：不做，輸出少一類 | **A**。它在 13.9.1 預設開啟 |
| D7 | 執行檔增加的上限 | A：+3 MB。B：+5 MB。C：不設 | **A** |
| D8 | artifacts 目錄（`-G`／`-A`／`--save-assets`） | A：與 13.9.1 雙向相容。B：只讀官方的。C：自訂 | **A**。第 10 節 A 層需要能讀 |
| D9 | 何時升對照版本 | A：固定到全部完成。B：跟著每個上游版本 | **A**，之後每半年看一次 |
| D10 | HTML 報告 | A：內嵌官方 `standalone.js` 等原檔。B：改寫 | **A** |

Linux 比照 [026 11.4](026-gh-glab-native.md)：以 macOS 為準，Linux 不提供原生版。如不同意請指出。

## 13. 實作 sub-issue 草案

維護者確認第 12 節後才建立。依序：

| # | 項目 | 依賴 | 驗收條件 |
|---|---|---|---|
| 1 | 覆蓋表與 fixture：固定頁面、官方結果、比對腳本 | — | 覆蓋表列出全部旗標、audit、artifact，漏項時測試失敗；fixture 不含本機路徑；重錄腳本先檢查版本 |
| 2 | 命令列、設定解析、路由（第 2、8 節） | 1 | 旗標、錯誤訊息、`--list-*`、結束狀態與官方固定結果相同；`PATH` 上有 `lighthouse` 時執行它；`true` 的啟動 CPU 無可量測增加 |
| 3 | Chrome 啟動、CDP pipe、清理（第 6 節） | 2 | 成功、失敗、逾時、SIGINT、SIGTERM 後沒有殘留行程與目錄；只用暫存設定檔；危險旗標被拒絕 |
| 4 | 導覽、基本 gatherer、json／csv 輸出、ICU | 3 | `-A` 能讀官方 artifacts；SEO 與純 CDP 的 audit 在 A 層與官方相同 |
| 5 | axe-core 與 accessibility；`THIRD_PARTY_NOTICES` | 4 | accessibility 各項與分數在 A、B 層相同；授權聲明齊全 |
| 6 | best-practices 與 SEO 其餘項目 | 4 | 兩類分數相同；可供 weave#117 的檢查使用 |
| 7 | HTML 報告 | 4 | 同一 LHR 產生的報告與官方相同（排除版本字串）；headless 瀏覽器開啟無 console 錯誤 |
| 8 | Trace 串流、處理、觀測指標、CLS、計分（`devtools`、`provided`） | 4 | A 層指標與官方相同；B 層在誤差內 |
| 9 | Speed Index 與截圖類 audit | 8 | 同上 |
| 10 | Lantern（`simulate`）與 precomputed data | 8、9 | A 層各指標誤差 ≤0.1%；B 層在誤差內 |
| 11 | insights 與其餘 performance audit（可再拆） | 8、10 | 全部 performance audit 在 A 層相同 |
| 12 | `-G`／`-A`／`--save-assets`、多 URL、`--view` | 4 | 官方與 rush 的 artifacts 可互讀 |
| 13 | agentic-browsing | 4 | 該類各項相同 |
| 14 | shim、大小與啟動成本驗收、文件 | 全部 | 增加量在 D7 上限內；沒有 Node 的機器上 `lighthouse <url>` 產生三種報告 |

`-A` 的讀取能力在第 4 項就要做，A 層比對才能開始。

## 14. 風險

| 風險 | 影響 | 因應 |
|---|---|---|
| Lantern 與 trace 分析無法逐值相同 | 分數和官方不同，使用者不信任 | 用同一份 artifacts 比對中間結果（相依圖、節點時間），不只比最終值 |
| 上游約每幾週發版，Chrome 更新改變 trace 事件 | 固定版本很快落後；新 Chrome 可能讓 audit 失效 | 固定版本；B 層記錄 Chrome 版本；失效時回報 audit `error`，不給假分數 |
| 範圍大（約 30,000 行），排在 #122 之前 | `gh`／`glab` 延後；長期維護成本高。收益只有「不必裝 Node」，CPU 節省不是依據 | 里程碑 4–7 先交付非效能的部分，之後可重新評估順序 |
| 解析不可信頁面的大型資料 | panic、記憶體暴增 | 上限、串流、`catch_unwind` |
| 授權遺漏 | 散布不合規 | 第 1 項就建覆蓋表，第 5 項建聲明 |

## 附錄 A：audit 清單

預設設定的 163 個。分類欄：P performance、A accessibility、B best-practices、S seo、G agentic-browsing。「trace」類中的 `insights/*` 與 Lantern 指標依第 5 節。

| 類別 | 數量 | 做法 |
|---|---|---|
| 純計算 | 23 | Rust 改寫 |
| 手動 | 11 | 靜態文字 |
| 頁面 JS | 18 | 沿用官方頁面 JS，Rust 判定 |
| trace | 43 | Rust 改寫（trace 處理／Lantern／insight） |
| axe | 68 | 原版 axe-core，Rust 包裝 |
| 合計 | 163 | |

### A.1 純計算（23）：Rust 改寫

| audit（`core/audits/`） | 分類 |
|---|---|
| `agentic/llms-txt` | G |
| `bf-cache` | P |
| `byte-efficiency/total-byte-weight` | P |
| `clickjacking-mitigation` | B |
| `deprecations` | B |
| `dobetterweb/geolocation-on-start` | B |
| `dobetterweb/inspector-issues` | B |
| `dobetterweb/notification-on-start` | B |
| `errors-in-console` | B |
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
| `valid-source-maps` | B |
| `webmcp-registered-tools` | G |
| `webmcp-schema-validity` | G |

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

### A.3 頁面 JS（18）：沿用官方頁面 JS，Rust 判定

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
| `non-composited-animations` | P |
| `seo/canonical` | S |
| `seo/crawlable-anchors` | S |
| `seo/hreflang` | S |
| `seo/is-crawlable` | S |
| `seo/link-text` | S |
| `seo/meta-description` | S |
| `trusted-types-xss` | B |
| `unsized-images` | P |
| `webmcp-form-coverage` | G |

### A.4 trace（43）：Rust 改寫（trace 處理／Lantern／insight）

| audit（`core/audits/`） | 分類 |
|---|---|
| `baseline` | B |
| `bootup-time` | P |
| `byte-efficiency/unminified-css` | P |
| `byte-efficiency/unminified-javascript` | P |
| `byte-efficiency/unused-css-rules` | P |
| `byte-efficiency/unused-javascript` | P |
| `diagnostics` | P |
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
| `redirects` | P |
| `screenshot-thumbnails` | P |
| `script-treemap-data` | P |
| `server-response-time` | P |
| `user-timings` | P |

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

29 個（`core/gather/gatherers/`）。

| artifact | gatherer | 類別 |
|---|---|---|
| DevtoolsLog | `devtools-log` | CDP 資料 |
| Trace | `trace` | trace |
| RobotsTxt | `seo/robots-txt` | CDP 資料 |
| WebMCP | `webmcp` | CDP 資料 |
| WebMcpSchemaIssues | `webmcp-schema` | CDP 資料 |
| LlmsTxt | `agentic/llms-txt` | CDP 資料 |
| AgentResourceDiscovery | `agentic/ard` | 頁面 JS |
| Accessibility | `accessibility` | axe |
| AnchorElements | `anchor-elements` | 頁面 JS |
| ConsoleMessages | `console-messages` | CDP 資料 |
| CSSUsage | `css-usage` | CDP 資料 |
| Doctype | `dobetterweb/doctype` | 頁面 JS |
| Inputs | `inputs` | 頁面 JS |
| IFrameElements | `iframe-elements` | 頁面 JS |
| ImageElements | `image-elements` | 頁面 JS |
| InspectorIssues | `inspector-issues` | CDP 資料 |
| JsUsage | `js-usage` | CDP 資料 |
| LinkElements | `link-elements` | 頁面 JS |
| MainDocumentContent | `main-document-content` | CDP 資料 |
| MetaElements | `meta-elements` | 頁面 JS |
| NetworkUserAgent | `network-user-agent` | CDP 資料 |
| Scripts | `scripts` | CDP 資料 |
| SourceMaps | `source-maps` | CDP 資料 |
| Stacks | `stacks` | 頁面 JS |
| Stylesheets | `stylesheets` | CDP 資料 |
| TraceElements | `trace-elements` | 頁面 JS |
| ViewportDimensions | `viewport-dimensions` | 頁面 JS |
| FullPageScreenshot | `full-page-screenshot` | 頁面 JS |
| BFCacheFailures | `bf-cache-failures` | CDP 資料 |
