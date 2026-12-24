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
2. 它判定符合的行才檢查是不是有效的 UTF-8。不是時，用和 grep 相同的旗標呼叫系統的 `regcomp` 與 `regexec`，以系統的結果為準。樣式在第一次需要時才編譯。
3. 開頭有 NUL 時改用逐位元組的規則。

第 1 點的例外是系統範圍比較大的集合。`[[:alpha:]]` 這類集合在內建的搜尋裡只有 ASCII，系統的還包含 `é`、`你` 等字母；加上 `-i` 時，系統的 `[k]` 還包含 Kelvin 符號（U+212A）。這時內建判定不符合不能算數，不是 ASCII 的行一律問系統的引擎。這也修正了有效 UTF-8 的行原本就有的差異。

單獨執行和合併的管線使用同一段程式。沒有符合的行就沒有多的工作（樣式含上述集合時例外：不是 ASCII 的行都要問系統的引擎）；有符合的行時，每行多一次檢查：先看是不是全為 ASCII，不是才檢查 UTF-8。找位元組和換行改用系統的 `memchr`，省下的時間比檢查多，量測見下文。

UTF-8 與 C 以外的 locale（例如 `ja_JP.SJIS`）用同一個方法檢查符合而且不是 ASCII 的行。這些 locale 加上非 ASCII 的樣式時，交給 `/usr/bin/grep`。

考慮過的其他做法：

- **看到無效位元組就把剩下的輸入交給 `/usr/bin/grep`：** 前面的行已經輸出，`-c`、`-n` 和 `-A`/`-B`/`-C` 要接續原本的計數；也要多啟動一個程式。
- **在 `src/regex.rs` 模擬 `regexec` 多讀幾個字元：** 結果取決於系統引擎的內部順序，`-o` 與沒有 `-o` 又不同，很難確認完全一致。

## 不受影響的部分

這些規則只在 macOS 量過，其他系統維持原本的行為。

Claude snapshot 裡的 `grep` 函式執行 ugrep。標準輸入不是有效的 UTF-8 時，rush 照舊交給 zsh，不使用這裡的規則。

## 驗證

`tests/grep_invalid_bytes.rs` 以 `/usr/bin/grep` 為對照，輸入是幾種片段的所有短組合，所以無效位元組會出現在符合位置的前、中、後。涵蓋標準輸入、檔案、`-r`、多個檔案和合併的管線。

CPU time（user + sys）的中位數，同一台電腦的 release 版，修改前後交錯執行，1 分鐘 load 約 17 至 19：

| 命令 | 輸入 | locale | 次數 | 修改前 | 修改後 |
|---|---|---|---|---|---|
| `true` | — | UTF-8 | 60 | 2.23 ms | 2.27 ms |
| `echo t \| grep t` | — | UTF-8 | 60 | 1.98 ms | 2.02 ms |
| `grep zq`，沒有符合 | ASCII，55 MB，150 萬行 | UTF-8 | 15 | 19.1 ms | 7.1 ms |
| `grep t`，每行符合 | 同上 | UTF-8 | 15 | 36.2 ms | 30.9 ms |
| `grep t`，每行符合 | 同上 | C | 15 | 34.3 ms | 28.6 ms |
| `cat f \| grep zq` | 同上 | UTF-8 | 15 | 19.5 ms | 7.9 ms |
| `grep -c 't.*e'` | 同上 | UTF-8 | 11 | 122.0 ms | 117.2 ms |
| `grep aq`，首字元最密集 | 每行 60 個 `a`，20 萬行 | UTF-8 | 15 | 31.0 ms | 29.9 ms |
| `grep t`，每行符合 | 含中文，30 萬行 | UTF-8 | 15 | 9.0 ms | 13.4 ms |

啟動的差距小於各次執行之間的變動。含中文而且符合的行，每行多約 15 ns，是檢查 UTF-8 的成本。`find` 先逐位元組看 16 個，再呼叫 `memchr`：首字元很常見時，每次都呼叫 `memchr` 反而較慢。

## 已知差別（這次之前就有）

- 行內有 NUL 時，`/usr/bin/grep` 的 `$` 也符合 NUL 之前的位置，rush 不符合（[#257](https://github.com/chrischeng-c4/rush/issues/257)）。
- stdout 和 stderr 分開導向時，`grep -q 樣式 檔案 不存在的檔案` 找到符合後，`/usr/bin/grep` 仍會回報不存在的檔案，rush 不會（[#258](https://github.com/chrischeng-c4/rush/issues/258)）。
