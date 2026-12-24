# 031 內建 `grep` 遇到無效的 UTF-8 時，和 `/usr/bin/grep` 相同

**P0 · Agent 執行**　GitHub [#243](https://github.com/chrischeng-c4/rush/issues/243)，屬於 [#101](https://github.com/chrischeng-c4/rush/issues/101)。

## 問題

UTF-8 locale 下，標準輸入有一行不是有效的 UTF-8 時，內建 `grep` 仍以位元組搜尋，會輸出 `/usr/bin/grep` 不輸出的行。`-c`、`-v`、`-q` 和狀態也跟著不同。搜尋檔案時沒有這個問題：內容不是有效 UTF-8 的檔案本來就交給 `/usr/bin/grep`。

## `/usr/bin/grep` 的規則（macOS 27，實測）

grep 對每一行呼叫系統的 `regexec`。`regexec` 從頭讀字元，**在得到結果之前**讀到無效的位元組就回報錯誤，grep 把錯誤當成「這一行不符合」。所以不是整行略過：

| 行 | `grep t` | 原因 |
|---|---|---|
| `\xe9t` | 不符合 | 先讀到無效位元組 |
| `t\xe9` | 不符合 | 符合後會多讀一個字元，正好無效 |
| `t abc \xe9` | 符合 | 得到結果時還沒讀到無效位元組 |

- 加上 `-o` 時，`regexec` 要回報位置，讀得更遠：`abc t \xe9` 用 `grep t` 符合，用 `grep -o t` 不符合，狀態也是 1。
- `-v` 會輸出這些「不符合」的行。
- 第一次讀到的內容（最多 32 KB）有 NUL 時，grep 改成一個位元組算一個字元。無效位元組不再是錯誤，`.` 只符合一個位元組，樣式裡的 `é`（U+00E9）符合位元組 `E9`。
- C locale 下每個位元組都是有效字元，沒有這些差別。

## 做法

[`src/sysgrep.rs`](../../src/sysgrep.rs)：

1. 內建的搜尋照舊。它判定不符合的行，`/usr/bin/grep` 也不會符合，不必再查。
2. 它判定符合的行才檢查是不是有效的 UTF-8。不是時，用和 grep 相同的旗標呼叫系統的 `regcomp_l` 與 `regexec`，以系統的結果為準。樣式在第一次需要時才編譯。
3. 開頭有 NUL 時改用逐位元組的規則。

單獨執行和合併的管線使用同一段程式。沒有符合的行就沒有多的工作；有符合的行時，每行多一次 UTF-8 檢查。

UTF-8 與 C 以外的 locale（例如 `ja_JP.SJIS`）用同一個方法檢查符合而且不是 ASCII 的行。這些 locale 加上非 ASCII 的樣式時，交給 `/usr/bin/grep`。

考慮過的其他做法：

- **看到無效位元組就把剩下的輸入交給 `/usr/bin/grep`：** 前面的行已經輸出，`-c`、`-n` 和 `-A`/`-B`/`-C` 要接續原本的計數；也要多啟動一個程式。
- **在 `src/regex.rs` 模擬 `regexec` 多讀幾個字元：** 結果取決於系統引擎的內部順序，`-o` 與沒有 `-o` 又不同，很難確認完全一致。

## 不受影響的部分

Claude snapshot 裡的 `grep` 函式執行 ugrep。標準輸入不是有效的 UTF-8 時，rush 照舊交給 zsh，不使用這裡的規則。
