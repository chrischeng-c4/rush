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

## 拒絕

- 其他子指令、沒有子指令、子指令前面有任何字（包括 `quiet`）。
- 說明中沒有列在上表的選項。
- 子指令不是直接寫出的文字：變數、命令替換、萬用字元、大括號展開。
- 執行時才組成、含有 `diskutil` 的命令字串，例如 `sh -c "diskutil $verb"`。
- 參數由另一個程式提供（`xargs`、`parallel`、`watch`、`find -exec`），即使子指令寫在前面。
- 同一段命令定義了名稱是 `list`、`info`、`apfs`、`listSnapshots` 或要到執行時才知道的 zsh global alias（`alias -g`、`galiases`），因為之後的 `eval`、`source` 會把子指令換掉。

裝置等參數要到執行時才知道時（例如 `diskutil info "$disk"`），rush 自己執行命令時會再用展開後的參數檢查一次；要交給其他 shell 執行的命令則拒絕，和工作區外的刪除相同。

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

- 命令名稱本身來自變數（`"$tool" list`）時，rush 自己執行才能判斷：它看到的是展開後的參數，是上表的形式就執行。要交給其他 shell 時，文字裡有 `diskutil` 就拒絕。
- snapshot 中使用者自己的 global alias 不檢查。

## 驗證

`tests/guard_diskutil.rs`：替身 `diskutil`，涵蓋 `--agent-prefix` 與 zsh、bash、sh 三個 shim。
