# 第三方授權聲明與 `rush --licenses`

對應議題：[#167](https://github.com/chrischeng-c4/rush/issues/167)。內建 Lighthouse（epic #162）之後會有更多第三方內容，所以先建立這個機制。

`THIRD_PARTY_NOTICES` 有四個部分。每一部分的授權文字都逐字取自原始來源，不手寫：

1. **Linked packages**：連結進執行檔的 Rust 相依套件。
2. **Code ported from other projects**：從其他專案移植或由其產生的 rush 原始碼。
3. **Rust standard library**：執行檔靜態連結的 Rust 標準函式庫。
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
| Google Workspace CLI（gws） | 0.22.5（commit `705fb0e`） | Apache-2.0，Copyright 2026 Google LLC | `src/google/workspace/` 的 11 個檔案與 `shared.md`。上游 v0.22.5 沒有 NOTICE 檔，只附 LICENSE。 |
| Lighthouse | 13.9.1（commit `a6af78f`；tag 物件是 `9f38e86`） | Apache-2.0，Copyright 2016-2021 Google LLC | `src/lighthouse.rs`、`src/lighthouse/` 的命令列與設定解析，以及 `src/lighthouse/data/` 的官方輸出。上游沒有 NOTICE 檔。 |
| faberline/core | 39a463a | MIT，Copyright (c) 2025 Chris Cheng | `src/google/kube.rs`、`src/google/storage.rs`。同一擁有者的專案，原始碼 adapted 自該 revision。 |

授權全文存在 `third_party/ported/<來源>/LICENSE`，由產生器讀取。每個來源的 `ORIGIN` 檔記錄來源網址、commit、著作權人、授權、已修改的說明，以及 rush 內的檔案清單。新增移植的檔案時，同一個 PR 要更新 `ORIGIN`。

「已修改的說明」只寫概要。逐行差異要和上游的對應 tag 比較。

## 3. Rust 標準函式庫

執行檔靜態連結 Rust 標準函式庫，授權是 Apache-2.0 OR MIT。依實際使用的 toolchain 版本 `1.99.1`（`rust-toolchain.toml`，rustc 1.99.1 的 commit `58cf8f9c3`）：

- `third_party/rust-std/1.99.1/LICENSE-APACHE` 與 `LICENSE-MIT` 取自 `rust-lang/rust` 的 `1.99.1` tag，commit `58cf8f9c35b355199727627d07ae34a4e2846d67`，和 toolchain 的 commit 相符。
- toolchain 自帶的 `share/doc/rust/COPYRIGHT.html` 寫的是「Apache-2.0 OR MIT，The Rust Project Developers」。
- toolchain 自帶的 `share/doc/rust/licenses/MIT.txt` 是範本（`Copyright (c) <year> <copyright holders>`），不是 Rust 的 MIT 授權檔，所以 MIT 文字不取自它。
- toolchain 自帶的 `Apache-2.0.txt` 正文與 tag 的 `LICENSE-APACHE` 逐字相同（按單字比對），只多了末尾的 APPENDIX 說明。採用 tag 的檔案。

測試檢查 `third_party/rust-std/` 的版本與 `rust-toolchain.toml` 的 `channel` 相符。升級 toolchain 時，要同時更新這個目錄。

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

「Not linked」的分類仍要人判斷。測試只能確認聲明和四個目標的實際結果一致。Windows 目標不在檢查範圍內。

## 7. 已知限制

- 測試需要 `~/.cargo/registry` 內有已下載的套件。找不到時，測試會先執行 `cargo fetch --locked`。只有本機目標連結的套件找不到時才會失敗；其他目標的套件找不到時，略過它的授權檔檢查並印出提示。
- 聲明只涵蓋上述四類內容。`rush` 還有測試用的 fixture（`tests/fixtures/google/`）含 gws 產生的文字，它們不進執行檔，不在本聲明範圍內。
