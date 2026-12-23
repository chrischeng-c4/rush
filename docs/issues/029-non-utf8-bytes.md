# 029 不是 UTF-8 的參數、環境變數與輸出要原樣傳遞

**P0 · Agent 執行**　GitHub [#237](https://github.com/chrischeng-c4/rush/issues/237)，屬於 [#101](https://github.com/chrischeng-c4/rush/issues/101)。

## 問題

Unix 的參數、環境變數和檔名是任意位元組。Rush 內部的字串是 Rust `String`，只能放 UTF-8。以前在入口用 `to_string_lossy` 轉換，無效的位元組變成 `U+FFFD`，外部程式收到的內容因此和呼叫端給的不同，也沒有錯誤訊息。

最嚴重的是 `rush -c 'echo hi > "$1"' x $'\xe9t'`：zsh 和 sh 在 APFS 上回報 `Illegal byte sequence`，舊版 rush 則成功寫入另一個檔名 `�t`。

## 做法

[`src/raw.rs`](../../src/raw.rs) 把每個無效位元組對應到一個字元，內部仍使用 `String`。

- **進入（`raw::text`）：** 位元組 `0x80`–`0xFF` 對應到 `U+10FE80`–`U+10FEFF`（第 16 平面的私用區）。輸入原本就有這 128 個字元時，它們的四個位元組也各自對應。因此兩個方向一一對應，任何輸入都能完整還原。
- **送出（`raw::bytes`、`raw::os`）：** 把這些字元還原成位元組。參數、環境變數和路徑經過 `sys::cstr`，內建命令的輸出經過 `Io::text`，錯誤訊息經過 `sys::err`，here-document 在寫入前還原。
- **展開後重新對應（`raw::settle`）：** `"$a$b"` 可能把兩個無效的片段接成一個有效字元，展開結束時重新計算。

考慮過的其他做法：

- 全部改用 `Vec<u8>`：要改寫展開、樣式、算術和所有內建工具，風險和成本遠大於收益。
- 看到無效位元組就交回 zsh：`$(...)`、`read` 和 glob 的結果要執行後才知道，那時不能重跑；也會增加 shell 回退。

## 內建工具與原生 CLI

內建工具（`cat`、`grep`、`ls` 等）、原生 `git`、`gh`、`glab`、`gcloud`、`gws` 和 `lighthouse` 不處理這種字元。參數含有無效位元組時，直接執行 `PATH` 上的原程式，不經過 zsh。`git` 另外檢查工作目錄與匯出的環境變數。

原生 CLI 沒有安裝原版時，回報參數不是 UTF-8，狀態為 2，不送出被改過的內容。

工具讀到的檔案內容不受影響，仍以位元組處理。

## 命令字串

- `rush -c`、腳本檔、標準輸入、`source` 和 `$'\xe9'`：在 rush 裡執行，位元組不變。
- `rush-agent` 的呼叫字串與 shim（`zsh -c`、`bash -c`、`sh -c`）的命令字串本身不是 UTF-8 時：維持原本的做法，整條原樣交回目標 shell。命令後面的位置參數不受此限制。

## 和 zsh 的已知差別

- 一個無效位元組算一個字元。zsh 的 `${#x}` 把字串結尾不完整的多位元組序列算成一個字元，例如 `$'\xe4\xbd'` 是 1；rush、sh 和 bash 是 2。樣式 `?`、`${x%?}` 和 `${x/?/X}` 則三者相同。
- `printf %q` 直接輸出這些位元組，zsh 輸出 `$'\351'`。兩種寫法重新讀入後的值相同。
- `[[ a < b ]]` 以內部的字元順序比較，無效位元組排在其他字元之後。

## 驗證

`tests/raw_bytes.rs` 以實際的 `/bin/zsh`、`/bin/sh` 和 rush 執行同一段命令，比較 stdout、stderr 與狀態。啟動成本以 `rush -c true` 比較修改前後的 release 版。APFS 不接受非 UTF-8 的檔名，所以「檔案存在」的情況無法在本機測試，只能比對錯誤和傳給外部程式的位元組。
