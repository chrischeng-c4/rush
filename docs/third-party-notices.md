# 第三方授權聲明與 `rush --licenses`

對應議題：[#167](https://github.com/chrischeng-c4/rush/issues/167)。內建 Lighthouse（epic #162）之後會有更多第三方內容，所以先建立這個機制。

## 範圍：哪些套件要列

列入的是**會連結進 rush 執行檔**的每個相依套件。判定方法是 `cargo tree -e normal`，分別跑 macOS（`x86_64`、`aarch64`）與 Linux（`x86_64`、`aarch64`）四個目標，取聯集。

| 套件 | 版本 | 何時連結 | 授權 |
|---|---|---|---|
| `libc` | 0.2.191 | 全部目標 | MIT OR Apache-2.0 |
| `ring` | 0.17.14 | macOS | Apache-2.0 AND ISC |
| `cfg-if` | 1.0.5 | macOS（由 `ring` 相依） | MIT OR Apache-2.0 |
| `getrandom` | 0.2.17 | macOS（由 `ring` 相依） | MIT OR Apache-2.0 |
| `untrusted` | 0.9.0 | macOS（由 `ring` 相依） | ISC |

`ring` 的授權檔共有四份，全部列出：`LICENSE`（ISC 與 Apache 的說明）、`LICENSE-BoringSSL`（來自 BoringSSL 的 Apache 2.0 程式碼）、`LICENSE-other-bits`（ISC 全文）、`third_party/fiat/LICENSE`（fiat-crypto，Apache 2.0），以及 `src/polyfill/once_cell/` 下的 Apache 與 MIT 兩份。`ring` 的 C 與組合語言程式碼由建置腳本編譯後進入執行檔，它們的授權也由 `ring` 條目涵蓋。

不列入的套件，理由也寫在 `THIRD_PARTY_NOTICES` 的「Not linked」段落：

| 套件 | 理由 |
|---|---|
| `cc` 1.14.0、`find-msvc-tools` 0.1.18、`shlex` 2.0.1 | `ring` 的建置相依（`build-dependencies`）。只在建置時執行，程式碼不進執行檔。`cc` 編譯出的 C 目的碼屬於 `ring`，由 `ring` 條目涵蓋。 |
| `windows-sys` 0.52.0、`windows-targets` 0.52.6、`windows_*` 0.52.6 | 只在 Windows 目標出現。rush 不支援 Windows 建置。 |
| `wasi` 0.11.1 | 只在 `target_os = "wasi"` 出現（`getrandom` 的條件相依）。 |
| `rush` 自己 | 本身的授權是 `LICENSE`（MIT），`rush --licenses` 會一併印出。 |

`rush` 的 `build.rs` 沒有相依套件。

## 授權文字的來源

授權文字不由人手寫。`THIRD_PARTY_NOTICES` 由 `tests/licenses.rs` 的 `regenerate_third_party_notices` 產生：它讀取 `$CARGO_HOME/registry/src/*/<套件>-<版本>/` 內的授權檔，原文放進檔案，只把路徑改寫成「套件-版本/檔名」，不寫本機路徑。

判定的依據是 `Cargo.lock`，不是 `Cargo.toml`。`Cargo.lock` 決定實際版本。

## 執行時行為

`rush --licenses` 印出 rush 的 `LICENSE`，接著是 `THIRD_PARTY_NOTICES`，結束狀態 0。

- 內容用 `concat!(include_str!(...))` 編進執行檔。執行時沒有讀檔，也沒有配置，所以不增加啟動成本。
- 它的解析位置與 `--version` 相同，在選項迴圈內。`-c`、`rush-agent` / `--agent-prefix`、shell shim 的路徑不經過這裡，行為不變。
- stdout 關閉時（例如 `rush --licenses | head -1`），和其他輸出一樣：`main` 已把 `SIGPIPE` 設為預設處理，行程由系統結束，stderr 不會有錯誤訊息。

## 更新聲明

相依新增、移除或升版後：

1. 重新產生聲明：

   ```text
   ! cargo test --locked --test licenses -- --ignored regenerate_third_party_notices
   ```

2. 檢查 `THIRD_PARTY_NOTICES` 的差異。新增的套件要自己判斷是否會連結進執行檔。列入或不列入都要寫理由。
3. 跑 `cargo test --locked --test licenses`。

如果沒有更新聲明，`tests/licenses.rs` 會失敗。它檢查四件事：

- `Cargo.lock` 的每個套件都在「Linked packages」或「Not linked」其中一段，且只在一段。
- 聲明中的套件和版本都還在 `Cargo.lock` 裡（移除後不能留下舊條目）。
- `cargo tree -e normal` 在四個目標上的聯集，等於「Linked packages」段落。
- 每個連結套件目錄內的授權檔，逐字出現在 `THIRD_PARTY_NOTICES` 中。

「Not linked」的分類仍要人判斷。測試只能確認聲明和四個目標的實際結果一致。Windows 目標不在檢查範圍內。

## 已知限制

- 測試需要 `~/.cargo/registry` 內有已下載的套件。`cargo test --locked` 會先下載，所以 CI 與本機都有。
- 聲明只涵蓋 Rust 相依。rush 沒有其他已連結的第三方原始碼；若日後加入（例如 Lighthouse 的資料），要在這份文件補上來源與授權。
