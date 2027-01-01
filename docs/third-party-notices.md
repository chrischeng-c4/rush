# 第三方授權聲明與 `rush --licenses`

對應議題：[#167](https://github.com/chrischeng-c4/rush/issues/167)。內建 Lighthouse（epic #162）之後會有更多第三方內容，所以先建立這個機制。

`THIRD_PARTY_NOTICES` 有四個部分。每一部分的授權文字都逐字取自原始來源，不手寫：

1. **Linked packages**：連結進執行檔的 Rust 相依套件。
2. **Code ported from other projects**：從其他專案移植或由其產生的 rush 原始碼。
3. **Rust standard library**：執行檔靜態連結的 Rust 標準函式庫，加上它自己連結的套件與 Unicode 資料。
4. **Not linked**：`Cargo.lock` 中不進執行檔的套件，附理由。

## 1. 會連結進執行檔的相依套件

列入的是**會連結進 rush 執行檔**的每個相依套件。判定方法是 `cargo tree -e normal`，分別跑四個目標：macOS（`x86_64`、`aarch64`）與 Linux（`x86_64`、`aarch64`），取聯集。

| 套件 | 版本 | 何時連結 | 授權 |
|---|---|---|---|
| `libc` | 0.2.191 | 全部目標 | MIT OR Apache-2.0 |
| `ring` | 0.17.14 | macOS | Apache-2.0 AND ISC |
| `cfg-if` | 1.0.5 | macOS（由 `ring` 相依） | MIT OR Apache-2.0 |
| `getrandom` | 0.2.17 | macOS（由 `ring` 相依） | MIT OR Apache-2.0 |
| `untrusted` | 0.9.0 | macOS（由 `ring` 相依） | ISC |

`ring` 的授權檔共有四份，全部列出：`LICENSE`、`LICENSE-BoringSSL`（來自 BoringSSL 的 Apache 2.0 程式碼）、`LICENSE-other-bits`（ISC 全文），以及 `third_party/fiat/LICENSE`。`src/polyfill/once_cell/` 下還有 Apache 與 MIT 兩份。`ring` 的 C 與組合語言程式碼由建置腳本編譯後進入執行檔，它們的授權也由 `ring` 條目涵蓋。

部分 `ring` 原始檔的著作權與授權寫在檔頭，而不是在 `LICENSE` 中：Intel、Google、OpenSSL Project Authors、Andy Polyakov（`Written by Andy Polyakov ... for the OpenSSL` 的檔頭）。產生器把每個套件的原始檔中含 `Copyright` 或 `Written by` 的行逐一列在該條目下，所以 ISC 條款的 Intel 與 Google 著作權行也列出了。

## 2. 移植或產生的程式碼

rush 的 `src/` 中有從其他專案移植，或依其原始碼產生的檔案。這些檔案的檔頭標示 `Ported` 或 `Generated from`。`tests/licenses.rs` 會掃描 `src/`，每個有標示的檔案都必須列在聲明中，漏列時測試失敗。

目前列入的有：

| 來源 | 版本 | 授權 | 內容 |
|---|---|---|---|
| Google Cloud SDK（gcloud CLI） | 594.0.1（macOS 套件 sha256 `2e51f02d…775a1`） | Apache-2.0，Copyright 2014-2026 Google LLC | `src/gcloud.rs`、`src/gcloud/config_write.rs`（以及後續 #397、登入 PR 加入的 gcloud 檔案，只需在 `ORIGIN` 的 `files:` 補上檔名）。官方套件頂層與 `lib/googlecloudsdk/` 下沒有 NOTICE 檔；`third_party/ported/google-cloud-sdk-594.0.1/LICENSE` 取自套件頂層 `LICENSE`（指向 Apache-2.0 的簡短聲明），並從同套件的 `lib/third_party/google/auth/LICENSE` 逐字補上完整 Apache-2.0 全文 `LICENSE-APACHE`。 |
| Google Workspace CLI（gws） | 0.22.5（commit `705fb0e`） | Apache-2.0，Copyright 2026 Google LLC | `src/google/workspace.rs`、`src/google/workspace/` 的 11 個檔案與 `shared.md`。上游 v0.22.5 沒有 NOTICE 檔，只附 LICENSE。 |
| Lighthouse | 13.9.1（commit `a6af78f`；tag 物件是 `9f38e86`） | Apache-2.0，Copyright 2016-2022 Google LLC | `src/lighthouse.rs`、`src/lighthouse/` 的命令列與設定解析、訊息格式、載入頁面與收集資料、`-A`、SEO 的 9 項與報告，以及 `src/lighthouse/data/` 的官方輸出、報告資料、在頁面執行的 JavaScript（`page.z`）與兩個語言檔。上游沒有 NOTICE 檔。 |
| trace_engine（Chrome DevTools） | 0.0.72 | **BSD-3-Clause**，Copyright 2014、2024 The Chromium Authors | `src/lighthouse/data/en-US.z`、`zh-TW.z` 內的 349 條訊息，以及 `src/lighthouse/network.rs` 中尋找主要文件的一段（#172）。 |
| lighthouse-stack-packs | 1.12.3（commit `0dd6b19`） | Apache-2.0，The Chromium Authors | 同上兩個檔案內的 157 條訊息，以及 `report.z` 內的名稱、圖示與英文說明（#172）。上游沒有 NOTICE 檔。 |
| third-party-web | 0.30.0（commit `a631d7a`） | MIT，Copyright (c) 2019 Patrick Hulce | `src/lighthouse/domains.rs` 的查找與 `src/lighthouse/data/entities.z`（#172）。 |
| tldts | 7.6.10（commit `2dba77d`） | MIT，Copyright (c) 2017 Thomas Parisot, 2018 Rémi Berson | `src/lighthouse/domains.rs` 的根網域（#172）。 |
| Public Suffix List | commit `12c041c` | **MPL-2.0** | `src/lighthouse/data/suffixes.z`（#172）。原始清單 `public_suffix_list.dat` 放在同一個 `third_party/ported/` 目錄，隨原始碼散布。 |
| axe-core 的 `valid-langs.js` | Lighthouse 13.9.1 內的複本 | **MPL-2.0**，Deque Systems, Inc. | `src/lighthouse/data/langs.z`（#172）：`hreflang` 用的語言代碼。原檔放在同一個 `third_party/ported/` 目錄，隨原始碼散布。 |
| robots-parser | 3.0.1（commit `dd032ec`） | MIT，Copyright (c) 2014 Sam Clarke | `src/lighthouse/robots.rs`（#172）。 |
| http-link-header | 1.1.4（commit `c0e0471`） | MIT，Copyright (c) 2016-2026 Jonas Hermsmeier, and contributors | `src/lighthouse/link_header.rs`（#172）。 |
| js-library-detector | 6.7.0（commit `418aeb7`） | MIT，Copyright (c) 2010-2016 Andrew Bredow, John Michel, and other contributors | `src/lighthouse/data/page.z` 內的 `library/libraries.js`，未修改（#172）。 |
| V8 | 14.6.202.34（commit `f9116f3`） | **BSD-3-Clause**，the V8 project authors | `src/lighthouse/date.rs`：`Date.parse`（#172）。 |
| chrome-launcher | 1.2.3（commit `0f9a637`） | Apache-2.0，Google Inc. | `src/lighthouse/chrome.rs`：預設旗標、參數順序與尋找 Chrome 的順序。上游沒有 NOTICE 檔。 |
| yargs-parser | 22.0.0（commit `553c808`） | ISC，Copyright (c) 2016, Contributors | `src/lighthouse/chrome_flags.rs`：拆解 `--chrome-flags`。 |
| faberline/core | 39a463a | MIT，Copyright (c) 2025 Chris Cheng | `src/google/kube.rs`、`src/google/storage.rs`。同一擁有者的專案，原始碼 adapted 自該 revision。 |

授權全文存在 `third_party/ported/<來源>/LICENSE`，由產生器讀取。每個來源的 `ORIGIN` 檔記錄來源網址、commit、著作權人、授權、已修改的說明，以及 rush 內的檔案清單。新增移植的檔案時，同一個 PR 要更新 `ORIGIN`。

「已修改的說明」只寫概要。逐行差異要和上游的對應 tag 比較。

**所有列出的移植檔都已修改。** 列入的 Rust 檔都用 rush 自己的模組重寫，沒有一個和上游檔案逐字相同（`shared.md` 只把版本欄位換成 `__VERSION__`，也算修改）。Apache-2.0 第 4(b) 條要求標示修改過的檔案，這一點由 `ORIGIN` 的 `modifications:` 與 Rust 檔的檔頭一起做到。`src/google/workspace/shared.md` 會原樣印給使用者，檔案內不加檔頭，修改只寫在 `ORIGIN`。

例外是 `src/lighthouse/data/` 的檔案。`en-US.z`、`zh-TW.z`、`entities.z` 是**未修改的上游檔案**，只是壓縮成 zlib 格式；`suffixes.z` 由 PSL 產生，`langs.z` 由 `valid-langs.js` 產生，`report.z` 是執行官方套件得到的資料，`page.z` 是官方送到頁面執行的程式碼，照原樣保存。它們的來源與雜湊在 `src/lighthouse/data/sources.tsv`。其他 6 個：它們不是上游的原始檔，而是執行官方 Lighthouse 得到的輸出（說明文字與清單），以及由預設設定產生的 audit 表。輸出照原樣保存，檔案內不能加檔頭，所以來源只寫在 `ORIGIN`。以後新增「未修改的上游檔案複本」時，也要在 `ORIGIN` 寫明沒有修改。

**測試只能偵測有標示來源的檔案。** `tests/licenses.rs` 掃描 `src/` 每個檔案的前 12 行，找 `Ported `、`Generated from`、`adapted from` 或 `Copyright `。沒有這些字樣的檔案，測試不知道它來自別處，所以移植卻沒有寫檔頭的程式碼不會被發現。新增移植的檔案時，必須先在檔頭標示來源，再更新 `ORIGIN`。測試也不能判斷「標示是否足夠」，那要靠審查。

### `src/google/workspace.rs` 的判斷（維護者要求，對照 gws 0.22.5）

結論：**需要來源標記，標為 `Ported in part`，並列入 `ORIGIN`。**

比對上游 tag `v0.22.5` 的 `crates/google-workspace-cli/src/main.rs`。`workspace.rs` 的程式結構是 rush 自己的（不用 clap，分派到 `cli`、`discovery`、`execute` 等 rush 自己的模組，沒有一行逐字相同的程式碼），但它依 `main.rs` 的行為重寫，並帶有上游的受保護內容：

- 錯誤與提示文字逐字取自上游：`No service specified. Usage: gws <service> <resource> [sub-resource] <method> [flags]`、`warning: unknown output format '…'; falling back to json (valid options: json, table, yaml, csv)`、`This is not an officially supported Google product.`。
- 指令分派的流程與上游 `run()` 相同：`--help`／`-h`、`--version`／`-V`／`version`、`schema`、`generate-skills`、`auth`，其餘當成服務名稱。
- `command_word`、`service_words` 對應上游的 `parse_service_and_version` 與 `filter_args_for_subcommand`（`--api-version` 與 `--api-version=`、`服務:版本` 的寫法）。
- 環境變數名稱（`GOOGLE_WORKSPACE_CLI_LOG`、`GOOGLE_WORKSPACE_CLI_SANITIZE_*`）與 `.env` 的讀取行為來自上游。

沒有標記的風險大於標記的成本，所以標記。這是「部分移植」，不是複製。

## 3. Rust 標準函式庫

執行檔靜態連結 Rust 標準函式庫，授權是 Apache-2.0 OR MIT。依實際使用的 toolchain 版本 `1.99.1`（`rust-toolchain.toml`，rustc 1.99.1 的 commit `58cf8f9c3`）：

- `third_party/rust-std/1.99.1/LICENSE-APACHE` 與 `LICENSE-MIT` 取自 `rust-lang/rust` 的 `1.99.1` tag，commit `58cf8f9c35b355199727627d07ae34a4e2846d67`，和 toolchain 的 commit 相符。
- toolchain 自帶的 `share/doc/rust/COPYRIGHT.html` 寫的是「Apache-2.0 OR MIT，The Rust Project Developers」。
- toolchain 自帶的 `share/doc/rust/licenses/MIT.txt` 是範本（`Copyright (c) <year> <copyright holders>`），不是 Rust 的 MIT 授權檔，所以 MIT 文字不取自它。
- toolchain 自帶的 `Apache-2.0.txt` 正文與 tag 的 `LICENSE-APACHE` 逐字相同（按單字比對），只多了末尾的 APPENDIX 說明。採用 tag 的檔案。

測試檢查 `third_party/rust-std/` 的版本與 `rust-toolchain.toml` 的 `channel` 相符。升級 toolchain 時，要同時更新這個目錄。

### 3.1 標準函式庫自己連結的套件與 Unicode 資料（#192）

標準函式庫又靜態連結一批外部套件。它們不在 rush 的 `Cargo.lock`，而在 toolchain 版本對應的 `rust-lang/rust` 的 `library/Cargo.lock`。每一個都逐一列出名稱、版本、著作權行與授權全文，存在 `third_party/rust-std-deps/<toolchain 版本>/<名稱>-<版本>/`，每個目錄有 `ORIGIN` 與授權檔（逐字取自 crates.io 的套件，`compiler_builtins` 與 `backtrace` 取自 tag）。檔名改過的在 `ORIGIN` 註明。原始檔檔頭另有著作權行、但授權檔沒寫到的（目前有 `gimli` 與 `compiler_builtins` 的 libm），列在 `ORIGIN` 的 `source-copyright:`。

為什麼不只引用 toolchain 的 `COPYRIGHT-library.html`：它的「Out-of-tree dependencies」列的是整個 `library/` 工作區（含建置與測試工具，例如 clap、rayon、wasm 的套件），並且和實際連結的不一致。1.99.1 的該檔沒有列出 `addr2line`、`adler2`、`miniz_oxide`、`object`、`compiler_builtins`，`memchr` 寫 2.8.0，實際連結的是 2.8.3。所以只當作對照，不當作清單。

**判斷哪些套件進執行檔：**

1. 從 tag 的 `library/Cargo.lock` 取 `std` 的相依，往下展開，再依 `library/std/Cargo.toml` 的 `[target.'cfg(...)'.dependencies]` 篩選 rush 的目標（`aarch64` 與 `x86_64` 的 macOS 與 Linux）。去掉只在其他目標出現的套件：`dlmalloc`、`fortanix-sgx-abi`、`hermit-abi`、`moto-rt`、`wasip1`／`wasip2`／`wasip3`、`r-efi`、`r-efi-alloc`、`vex-sdk`、`windows-link`、`unwinding`；去掉只在測試用的 `rand`、`rand_xorshift`；去掉 `compiler_builtins` 的建置相依 `cc`、`shlex`，它們只在建置 toolchain 時執行。
2. 用 toolchain 自帶、已編好的 rlib 核對：`lib/rustlib/<host>/lib/` 的 `lib<名稱>-*.rlib`，並讀裡面的 `/rust/deps/<名稱>-<版本>` 路徑確認版本。`hashbrown` 的選用相依 `foldhash` 在 `Cargo.lock`，但沒有 rlib，所以不列入。`std_detect`、`panic_unwind`、`unwind`、`rustc_std_workspace_*` 等是樹內的套件，由 Rust 本身的授權涵蓋。`getopts`、`test`、`proc_macro`、`profiler_builtins`、`rustc_literal_escaper` 的 rlib 在 toolchain 裡，但一般程式不連結它們。

結果（1.99.1）：

| 套件 | 版本 | 授權 |
|---|---|---|
| `addr2line` | 0.27.1 | Apache-2.0 OR MIT |
| `adler2` | 2.0.1 | 0BSD OR MIT OR Apache-2.0 |
| `backtrace`（樹內的 submodule） | 0.3.76 | MIT OR Apache-2.0 |
| `cfg-if` | 1.0.4 | MIT OR Apache-2.0 |
| `compiler_builtins`（樹內） | 0.1.160 | MIT AND Apache-2.0 WITH LLVM-exception AND (MIT OR Apache-2.0) |
| `gimli` | 0.34.0 | MIT OR Apache-2.0 |
| `hashbrown` | 0.17.1 | MIT OR Apache-2.0 |
| `libc` | 0.2.189 | MIT OR Apache-2.0 |
| `memchr` | 2.8.3 | Unlicense OR MIT |
| `miniz_oxide` | 0.9.1 | MIT OR Zlib OR Apache-2.0 |
| `object` | 0.39.1 | Apache-2.0 OR MIT |
| `rustc-demangle` | 0.1.28 | MIT/Apache-2.0 |

`libc` 這一筆是標準函式庫自己的 0.2.189，和 rush 直接相依的 `libc`（`Cargo.lock` 的版本）是兩份不同的版本，各自列出。

`compiler_builtins` 內含 `libm` 的數學函式，部分來自 musl，著作權人不同。所以它有兩個授權檔：自己的 `LICENSE.txt`，以及 `LICENSE-LIBM.txt`（tag 的 `library/compiler-builtins/libm/LICENSE.txt`，只改檔名）。

**樹內但著作權人不同的程式碼。** `COPYRIGHT-library.html` 的「In-tree files」除了 Unicode 還有三個例外：

- `library/backtrace`：連結進執行檔，是獨立的 repo，有自己的 `LICENSE-MIT`（Alex Crichton），所以在上表單獨列出。它編進 `std`，沒有自己的 rlib。
- `library/std/src/sync/mpmc`：著作權 2019 The Crossbeam Project Developers，授權和 Rust 相同，tag 內沒有另外的授權檔，所以寫在標準函式庫條目的著作權行。
- `library/std/src/sys/sync/mutex/fuchsia.rs`：只用於 Fuchsia，不列入。

**Unicode 資料。** `library/core/src/unicode` 的資料表來自 Unicode，授權是 Unicode-3.0，著作權 `1991-2024 Unicode, Inc`（`COPYRIGHT-library.html` 的「In-tree files」）。條款全文放在 `third_party/rust-std-deps/<版本>/unicode-data-<版本>/LICENSE-UNICODE-3.0`，取自 toolchain 的 `share/doc/rust/licenses/Unicode-3.0.txt`。

**測試。** `tests/licenses.rs` 不連網。需要 toolchain 的檔案時，用 `rustc --print sysroot` 找；找不到就以清楚的訊息失敗，不會悄悄通過：

- `rustc -vV` 的版本與 commit 要和 `rust-toolchain.toml`、`third_party/rust-std/<版本>/ORIGIN` 相符。toolchain 版本改變而這一節沒更新時失敗。
- toolchain 的 rlib 去掉樹內套件後，要和列出的套件完全一致（名稱），多一個或少一個都失敗。版本用套件自己的 rlib 或 `libstd` 的 rlib 裡的 `/rust/deps/` 路徑核對。`adler2` 與 `compiler_builtins` 沒有這種路徑，版本無法由測試核對，更新 toolchain 時要人工對照 `library/Cargo.lock`。
- 每個套件的授權檔逐字出現在聲明中，`copyright:` 的每一行都要逐字出現在它的授權檔中。
- 聲明的標準函式庫段落要和產生器的輸出完全相同，所以手改授權或著作權行也會失敗。

## 4. 不列入的套件

`Not linked` 段落列出 `Cargo.lock` 中不進執行檔的套件，並寫明理由：

| 套件 | 理由 |
|---|---|
| `cc` 1.14.0、`find-msvc-tools` 0.1.18、`shlex` 2.0.1 | `ring` 的建置相依，只在建置時執行，程式碼不進執行檔。`cc` 編出的 C 目的碼屬於 `ring`，由 `ring` 條目涵蓋。 |
| `windows-sys` 0.52.0、`windows-targets` 0.52.6、`windows_*` 0.52.6 | 只在 Windows 目標出現。rush 的 macOS 與 Linux 執行檔不含它們。 |
| `wasi` 0.11.1+wasi-snapshot-preview1 | 只在 `target_os = "wasi"` 出現（`getrandom` 的條件相依）。macOS 與 Linux 執行檔不含它。 |

`rush` 自己的 `build.rs` 沒有相依套件。

## 5. 執行時行為

`rush --licenses` 印出 rush 的 `LICENSE`，接著是 `THIRD_PARTY_NOTICES`，結束狀態 0。

- 內容用 `concat!(include_str!(...))` 編進執行檔。執行時沒有讀檔，也沒有配置，所以不增加啟動成本。
- 解析位置與 `--version` 相同，在選項迴圈內。`-c`、`rush-agent` / `--agent-prefix`、shell shim 的路徑不經過這裡，行為不變。
- stdout 關閉時（例如 `rush --licenses | head -1`），和其他輸出一樣：`main` 已把 `SIGPIPE` 設為預設處理，行程由系統結束，stderr 不會有錯誤訊息。

## 6. 更新聲明

相依新增、移除或升版後：

1. 重新產生聲明：

   ```text
   ! cargo test --locked --test licenses -- --ignored regenerate_third_party_notices
   ```

2. 檢查 `THIRD_PARTY_NOTICES` 的差異。新增的套件要自己判斷是否會連結進執行檔。列入或不列入都要寫理由。
3. 跑 `cargo test --locked --test licenses`。

移植程式碼或 toolchain 變動時，也要更新 `third_party/` 下的 `ORIGIN`、授權檔，然後重新產生。

如果沒有更新聲明，`tests/licenses.rs` 會失敗。測試檢查的項目：

- `Cargo.lock` 的每個套件都在「Linked packages」或「Not linked」其中一段，且只在一段。
- 聲明中的套件和版本都還在 `Cargo.lock` 裡（移除後不能留下舊條目）。
- `cargo tree -e normal` 在四個目標上的聯集，等於「Linked packages」段落。
- 每個連結套件目錄內的授權檔逐字出現在聲明中，原始檔的著作權行也出現。
- `src/` 中每個標示移植的檔案都列在「Code ported from other projects」段落中，且列出的檔案都存在。
- `third_party/` 下每個授權檔逐字出現在聲明中，Rust 標準函式庫的版本與 `rust-toolchain.toml` 相符。
- 標準函式庫連結的套件與 toolchain 的 rlib 一致（見 3.1）。

「Not linked」的分類仍要人判斷。測試只能確認聲明和四個目標的實際結果一致。Windows 目標不在檢查範圍內。

## 7. 已知限制

- 測試需要 `~/.cargo/registry` 內有已下載的套件。找不到時，測試會先執行 `cargo fetch --locked`。只有本機目標連結的套件找不到時才會失敗；其他目標的套件找不到時，略過它的授權檔檢查並印出提示。
- 聲明只涵蓋上述四類內容。`tests/fixtures/google/gws-cli/` 的測試資料含 gws 產生的文字與 Google 的 Discovery 文件，不進執行檔，不在本聲明範圍內；但那個目錄附上 Apache-2.0 授權副本（`LICENSE`，和 `third_party/ported/googleworkspace-cli-0.22.5/LICENSE` 逐字相同，`SOURCE.md` 說明），隨原始碼散布時授權文字跟著走。
- `tests/gcloud_suite/`（#396）的靜態指令覆蓋表 TSV 由 SDK 594.0.1 產生，不進執行檔，不在本聲明範圍內；該目錄附上來源與授權聲明（`tests/gcloud_suite/LICENSE` 含套件頂層 `LICENSE` 原文與衍生聲明，`metadata.tsv` 記錄版本、套件與 `gcloud_completions.py` 的 SHA-256）。
- 標準函式庫的套件清單以 rlib 與 `library/Cargo.lock` 為準，只涵蓋 rush 的四個目標。換成其他目標（例如 Windows、wasm）要重做 3.1 的判斷。
