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

兩種字串不能混用：

- **shell 的字串**（命令文字、展開結果、變數、要傳給程式的參數）一定對應過，送出時還原。
- **工具自己讀到的資料**（檔案內容、走訪資料夾得到的名稱、`std::env` 的值）沒有對應過，送出時不還原，用 `sys::plain` 和 `tools::msg`。

混用會把檔名裡本來就有的 `U+10FE80`–`U+10FEFF` 改成別的位元組，guard 也會判斷到別的路徑。因此 agent 的呼叫字串、shim 的命令字串和 guard 用到的路徑都遵守同一規則。

考慮過的其他做法：

- 全部改用 `Vec<u8>`：要改寫展開、樣式、算術和所有內建工具，風險和成本遠大於收益。
- 看到無效位元組就交回 zsh：`$(...)`、`read` 和 glob 的結果要執行後才知道，那時不能重跑；也會增加 shell 回退。

## 內建工具與原生 CLI

內建工具（`cat`、`grep`、`ls` 等）、原生 `git`、`gh`、`glab`、`gcloud`、`gws` 和 `lighthouse` 不處理這種字元。參數含有無效位元組時，直接執行 `PATH` 上的原程式，不經過 zsh。`git`、`gh` 和 `glab` 另外檢查工作目錄。`git` 檢查所有匯出的環境變數，其他原生 CLI 檢查自己會讀的變數（例如 `GH_*`、`CLOUDSDK_*`、`HOME`）。

這些 CLI 沒有安裝原版時，回報參數或變數不是 UTF-8，狀態為 2，不送出被改過的內容。

原生 `git` 的設定檔是工具自己讀到的資料，不經過 `raw`（[#277](https://github.com/chrischeng-c4/rush/issues/277)）：

- 有效的 UTF-8：值與區段名稱（例如 `[branch "中文"]`）的位元組不變。
- 檔案裡有任何無效的位元組，註解也算：在寫入前把整個命令交給官方 git，原因記為 `config-file`；`git push` 對象的設定檔則記為 `state`。這和參數的規則一致，不必判斷哪個值會用到。
- `git push` 的 remote 名稱或 URL 含非 ASCII 字元：交給官方 git，原因記為 `state`。官方 git 在 macOS 會先轉換參數的 Unicode 形式（`core.precomposeUnicode`），設定檔裡的名稱則不轉換。寫在設定檔裡的，等原生 `push` 處理追蹤 ref 的結果和官方 git 相同（[#259](https://github.com/chrischeng-c4/rush/issues/259)）再由 rush 執行。

工具讀到的檔案內容不受影響，仍以位元組處理。UTF-8 locale 下，`grep` 讀到無效位元組時的規則見 [031](031-grep-invalid-bytes.md)。

## 命令字串

- `rush -c`、腳本檔、標準輸入、`source` 和 `$'\xe9'`：在 rush 裡執行，位元組不變。
- `rush-agent` 的呼叫字串與 shim（`zsh -c`、`bash -c`、`sh -c`）的命令字串：同樣在 rush 裡執行。以前命令字串裡只要有一個不是 UTF-8 的位元組（註解裡也算），整條就交給目標 shell，guard 沒有檢查；現在 guard 會先檢查。需要回退時，目標 shell 收到的是原始位元組。
- `source` 的檔案：同樣由 guard 檢查，不再因為不是 UTF-8 就整條交給目標 shell。

## 和 zsh 的已知差別

- 一個無效位元組算一個字元。zsh 的 `${#x}` 把字串結尾不完整的多位元組序列算成一個字元，例如 `$'\xe4\xbd'` 是 1；rush、sh 和 bash 是 2。樣式 `?`、`${x%?}` 和 `${x/?/X}` 則三者相同。
- 輸入中原本就有的 `U+10FE80`–`U+10FEFF` 會原樣傳遞，但 `${#x}`、`?` 和 `${x%?}` 把它當成四個字元。
- 找不到命令時，訊息裡的 `U+10FE80`–`U+10FEFF` 顯示成 `\M-t` 這類寫法，zsh 顯示字元本身。
- `source` 的檔案不是 UTF-8 時改在 rush 裡執行，所以也有 rush 讀 UTF-8 檔案時的既有差別，例如換行前的 CR 會去掉，錯誤訊息的前綴不同。
- `printf %q` 直接輸出這些位元組，zsh 輸出 `$'\351'`。兩種寫法重新讀入後的值相同。
- `[[ a < b ]]` 以內部的字元順序比較，無效位元組排在其他字元之後。

## 驗證

`tests/raw_bytes.rs` 以實際的 `/bin/zsh`、`/bin/sh` 和 rush 執行同一段命令，比較 stdout、stderr 與狀態。也包含保留字元本身、guard 判斷的路徑與走訪資料夾的工具（垃圾桶已於 2026-12-31 移除，見 [#330](https://github.com/chrischeng-c4/rush/issues/330)）。APFS 不接受非 UTF-8 的檔名，所以「檔案存在」的情況無法在本機測試，只能比對錯誤和傳給外部程式的位元組。

啟動成本以同一台電腦的 release 版比較，每種 60 次，取執行指令數的中位數：

| 命令 | 修改前 | 修改後 |
|---|---|---|
| `true` | 26.87M | 26.71M |
| `true`，環境多 20 KB | 28.29M | 28.07M |
| `cat f \| grep \| wc -l` | 35.30M | 35.17M |
| 20 次 `echo` 迴圈 | 28.01M | 28.00M |

差距都在 1% 內，小於各次執行之間的變動。電腦負載高，CPU 時間的變動太大，不用來下結論。
