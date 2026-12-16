# 019 bash 與 sh

- 已實作 [sh、bash、zsh shim 路由](../../src/agent.rs)與[多方言測試](../../tests/multi_agent_shims.rs)。Claude Code 外層 login zsh 和內層 prefix 的重複回退另見 [020](020-claude-prefix-fallbacks.md)。
- 優先級：P1
- 依賴：001（量出 bash 與 sh 的形式）、011（agent 模式先與 zsh 結果相同）、003a 至 003e（zsh 的工作先完成；共用的 parser 與展開規則先做）

## 目標

rush 替換 agent 的 zsh、bash 與 sh（2026-12-13，使用者決定）。本議題在階段 2，接在 zsh 的工作（003a 至 003e）之後。

## 問題

事實（2026-12-13，本機檢查，rush:console 提供）：

- Claude Code 的 Bash tool 名字叫 Bash，但它執行的是使用者的 shell。本機 `SHELL` 是 `/bin/zsh`，`~/.claude/shell-snapshots` 的 35 份 snapshot 都是 zsh snapshot。所以本機的參照是 zsh；使用者的 shell 是 bash 時，參照是 bash。
- `src/agent.rs` 的 `zsh_path` 對名稱為 `snapshot-bash-` 的 snapshot 選擇 `bash`，但只為了把命令交給它（hand over）。
- 由 rush 自己執行的呼叫：`run` 對所有呼叫設定 `sh.opts.zsh = true`，不看 shell 的種類。也就是說，bash 的呼叫會用 zsh 的語意執行，沒有被比對過。
- agent 直接啟動 `bash`（1,034 次）與 `sh`（787 次），合計約 0.4%（占 408,291 個命令，2026-12-13）。
- hook 與 status line 用 `/bin/sh -c`。次數與 CPU **未量測**。

## 範圍

1. **rush 自己選擇規則**：由 invocation 決定使用 zsh、bash 或 sh 的規則，不需要任何設定。
2. **已知差異**，每項先量，再接手（並與該 shell 比對）或回退：
   - 未加引號的變數的 word splitting；
   - glob 沒有符合時的行為（zsh 的部分由 011 處理）；
   - 陣列的第一個索引（bash 從 0 開始，zsh 從 1 開始）；
   - pipeline 的最後一段；
   - `echo` 的跳脫字元；
   - `read`；
   - `PIPESTATUS`（bash）與 zsh 的 `pipestatus`。
3. **`bash -c '...'`、`sh -c '...'`**：agent 直接啟動的形式。只接手被證明的形式。
4. **script 檔**：開頭是 `#!/bin/bash` 或 `#!/bin/sh` 的檔案。
5. **hooks 與 status line**：`/bin/sh -c`。先量次數與 CPU（同 003e 的做法），再決定。
6. **比對的參照**：是該呼叫實際會用的 bash。macOS 的 `/bin/bash` 是 3.2；Homebrew 可能有較新的 bash。測試對 zsh、bash、sh 三個 shell 各比對。

## 2026-12-13 的行為與修正

- 原本 `run` 對所有 agent 呼叫設定 `sh.opts.zsh = true`。bash 呼叫可能得到 zsh 的結果，而且沒有錯誤訊息。
- [011](011-agent-mode-differs-from-zsh.md) 第 6 點已將 prefix 的 `snapshot-bash-` 呼叫交給 bash。shell shim 則依入口名稱選擇方言，無法確認相容時保留原 shell。

## 不在範圍

- 新增 in-process 工具（那是 004 至 007）。
- 改變 bash 或 sh 本身。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] rush 由 invocation 選擇 zsh、bash 或 sh 的規則，不需要任何 `RUSH_*` 變數或設定檔。
- [ ] 上面每項已知差異有一行結論：接手（並與該 shell 比對）、回退，或不做。
- [ ] 測試對 zsh、bash、sh 各比對 stdout、stderr、結束狀態，C 與 en_US.UTF-8 各一次。
- [ ] 比對用的 bash 是呼叫實際會使用的 bash；測試記錄版本（macOS 的 3.2，與 Homebrew 的版本若有）。
- [ ] 測試涵蓋 `bash -c '...'`、`sh -c '...'`、`#!/bin/bash` 與 `#!/bin/sh` 的 script 檔。
- [ ] hooks 與 status line 的次數與 CPU 量測結論寫入本 issue。
- [ ] 每個接手的形式在 `RUSH_TOOL_STRICT=1` 下不印出 `not an in-process form`。
- [ ] 用 001 的模式重算 bash 與 sh 的路線與原因。

## 風險

- bash 3.2 與較新版本的行為不同。比對的版本要寫清；版本不同時回退。
- 把 zsh 的規則用在 bash 呼叫上，會改變結果且不報錯。這是本議題最大的風險。
- hooks 與 status line 在 Claude Code 之外執行時，環境不同。量測要在 Claude Code 的呼叫環境中做。
