# 014 `git` 讀取命令

- 狀態：未開始
- 優先級：P1
- 依賴：008（試行與追蹤要先就位）、010（in-process 的安全）

## 問題

`git` 是 agent 最常用的程式（33,394 次，2026-12-13，占 Bash 命令的一部分）。使用的分布：

| 命令 | 占 `git` 的比例 |
|---|---:|
| `show` | 13% |
| `diff` | 12% |
| `status` | 11% |
| `log` | 11% |
| `grep` | 7% |
| `ls-tree` | 4% |
| `rev-parse` | 2% |
| `branch`、`ls-files` | 各 1% |

CPU（中位數，2026-12-13，repo 有 247 個檔案）：`git --version` 8.4 ms；`git rev-parse HEAD` 9.3 ms；`git status --short` 13.7 ms；`git log --oneline -20` 11.4 ms；`git diff --stat` 10.2 ms。

`git` 的啟動成本比 `gh` 低，所以每次呼叫省下的 CPU 少；但次數多，累計的上限約 270 s（14 天，粗估）。

## 範圍

依下列順序，每個命令各自一個形式清單，只接手被證明的形式：

1. `rev-parse`（`HEAD`、`--show-toplevel`、`--git-dir` 等常用形式）。
2. `ls-files`、`ls-tree`。
3. `branch`（只讀的列出形式）。
4. `status`（`--short` 與 `--porcelain` 的常用形式）。
5. `show`、`diff`、`log`。
6. `grep`（`git grep`，只接手常用形式）。

其餘形式與選項交給 `git`（回退）。

## 不在範圍

- 會寫入的命令（`add`、`commit`、`switch`、`checkout`、`worktree`、`fetch`、`push`）。那是 [015](015-git-writes-and-network.md)。
- 網路操作。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] 每個命令的形式清單，附一個匿名的例子。
- [ ] 用一個測試 repo（由測試建立，不使用使用者的 repo）比對 stdout、stderr、結束狀態，與 `git` 相同；C 與 en_US.UTF-8 各一次。
- [ ] 測試 repo 包含：`.gitattributes`（eol、textconv、diff driver）、`.gitconfig` 的 `diff.*`、`color.ui`、`core.quotePath`、unicode 檔名、二進位檔、CRLF 檔、重新命名（rename）、submodule、大量檔案（至少 247 個檔案）。
- [ ] `status`、`diff` 與 `log` 在有與沒有 `.git/index.lock` 時的行為與 `git` 相同。
- [ ] `log --show-signature` 與 `log.showSignature` 的設定：無法證明相同時，交給 `git`。
- [ ] `RUSH_TOOL_STRICT=1` 下，接手的形式不印出 `not an in-process form`。
- [ ] 量測：每個命令的 CPU 差值寫入 BENCHMARKS.md。

## 風險

- **`git diff` 與 `git log` 的輸出很細**：`diff` 受 `diff.*` 設定、`.gitattributes`（textconv、diff driver）、rename 偵測、`--stat` 寬度（非終端機時的預設寬度）影響。`log` 受 `--pretty`、`--format` 的占位符、日期格式、`log.decorate`、`log.showSignature` 影響。只要有一個設定沒有被考慮，輸出就不同。
- **設定（config）**：`~/.gitconfig`、repo 的 `.git/config`、`include`、環境變數（`GIT_*`）都會改變結果。接手前要列出影響的設定；遇到不在清單中的設定，交給 `git`。
- **屬性（attributes）**：`status` 與 `diff` 會讀 `.gitattributes`，影響 eol 轉換與 textconv。
- **hooks 與外部程式**：`core.fsmonitor` 會在 `status` 時啟動外部程式；`diff.external` 會執行外部 diff。遇到這些設定，交給 `git`。
- **index 的寫入**：`status` 會嘗試更新 index；與其他 `git` 程序的 lock 互動要與 `git` 相同。
- **pager**：非終端機時沒有 pager，但 `core.pager`、`PAGER` 設定要確認。
- **signing**：`log --show-signature` 會呼叫 gpg。無法證明結果相同時，交給 `git`。
