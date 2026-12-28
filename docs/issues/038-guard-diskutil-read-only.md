# 038 · guard 放行 `diskutil` 的四種唯讀形式

- 議題：[#367](https://github.com/chrischeng-c4/rush/issues/367)，屬於 [#101](https://github.com/chrischeng-c4/rush/issues/101)
- 維護者決定（2026-12-27）：只放行下列四種，其他 `diskutil` 一律照舊拒絕。

## 放行的形式

| 形式 | 可以出現的選項 |
|---|---|
| `diskutil list …` | `-plist` |
| `diskutil info …` | `-plist`、`-all` |
| `diskutil apfs list …` | `-plist` |
| `diskutil apfs listSnapshots …` | `-plist` |

子指令（`list`、`info`、`apfs` 與它後面那一個字）必須照上面的大小寫直接寫出，而且緊接在 `diskutil` 之後。裝置名稱、掛載點、`internal`、`external` 等不以 `-` 開頭的參數原樣傳給 `diskutil`。`diskutil` 這個名稱用既有的規則辨認：完整路徑、`command`、`env` 等前綴、引號與跳脫。macOS 上其他大小寫的名稱（`DISKUTIL`）仍被認出是 `diskutil`，但不放行。

選項清單來自 `man diskutil`（macOS 27.2）。這四個子指令在說明中都只顯示資訊。

## 什麼時候放行

- **rush 自己啟動 `diskutil` 時**：啟動前檢查展開後的參數，必須是上表的形式。例如 `diskutil info "$disk"`、`for` 迴圈、`$tool $verb` 展開後剛好是 `diskutil list`，都依最後的參數判斷。
- **命令要交給其他 shell 時**：整段命令必須是簡單寫法才放行。簡單寫法指直接寫出的字、簡單引號、`;`、`&`、`|`、換行與寫入檔案的重導（`>&` 後面只能是數字），沒有反斜線、`$`、反引號、萬用字元、大括號、括號或輸入重導，而且每個程式都是 `diskutil` 或少數只處理文字的工具（`grep`、`head`、`tail`、`wc`、`cat`、`cut`、`tr`、`uniq`、`sort`、`plutil`、`jq` 等）。
- Claude Code 包在命令外面的固定外層不算，只看裡面的命令。

## 拒絕

- 其他子指令、沒有子指令、子指令前面有任何字（包括 `quiet`）。
- 說明中沒有列在上表的選項。
- 子指令不是直接寫出的文字（命令名稱也來自變數、由 rush 自己啟動的情形除外）。
- 命令字串（`sh -c`、`eval`、`env -S`、here-document 等）裡的 `diskutil`。
- 參數由另一個程式提供（`xargs`、`parallel`、`watch`、`find -exec`）。
- 其他寫法。

## 不放行的別名

`diskutil` 還接受一些寫法，這次沒有放行：

| 寫法 | 來源 |
|---|---|
| `information` | `man diskutil` |
| `ap`（代替 `apfs`） | `man diskutil` |
| `listVolumeSnapshots` | `man diskutil` |
| `listSnaps`、`snapshots`、`snaps`、`snap` | 不在說明裡，只出現在執行檔的字串中，行為沒有文件 |
| 大小寫不同的子指令 | 說明沒有寫子指令是否分大小寫 |

## 不變的部分

- `sudo`、`doas`、`dd`、`mkfs*` 的判斷。
- 只能用文字判斷的地方（rush 讀不懂的命令、名稱執行時才知道的命令）：文字裡有 `diskutil` 就拒絕。

## 列為限制

- bash snapshot 的請求由 bash 執行時，只有簡單寫法放行；`for` 迴圈或含變數的寫法仍拒絕，因為 rush 無法在啟動前檢查 bash 的參數。
- snapshot 中使用者自己的定義不在這項檢查範圍內。

## 驗證

`tests/guard_diskutil.rs`：替身 `diskutil`，涵蓋 `--agent-prefix` 與 zsh、bash、sh 三個 shim。
