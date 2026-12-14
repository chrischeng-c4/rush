# 003e 最後一段改變 shell

- 狀態：已完成（`opts.zsh` 啟用 zsh `LASTPIPE`，最後一段於 shell process 內執行）
- 優先級：P1
- 依賴：001、011。排序依 008 步驟 1 的 trace。

## 問題

pipeline 的最後一段是會改變 shell 狀態的命令（例如 `cd`、`export`）時，目前交給 zsh。占全部 call 的 0.1%（7 筆，2026-12-13）。路由規則目前把這類 pipeline 交給 zsh。

hooks 與 status line 不在本議題內：見 [019](019-bash-and-sh.md)。

## 範圍

1. 確認這類命令（`cd`、`export`）在 rush 內保持相同結果，包括 `cd` 後的目錄、`export` 後的變數，以及 pipeline 中最後一段的子 shell 行為。確認之後才接手；否則維持 zsh（回退）。

## 不在範圍

- hooks 與 status line（見 [019](019-bash-and-sh.md)）。
- Claude Code 的 hook 設定與 status line 的設定（由使用者自己改，見 008 的不在範圍）。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] `cd`、`export` 的接手（若有）：pipeline 最後一段的結果與 zsh 相同，包括目前目錄與變數。
- [ ] 用 001 的模式重算：最後一段改變 shell 的次數降到 0，或寫明每個回退的理由。

## 風險

- `cd` 與 `export` 的副作用若在子 shell 中執行，結果會不同。

## 結論（2026-12-14）

- **接手（zsh dialect）**：在 `Shell::launch_stage` 中，當 `last && self.opts.zsh` 時直接於目前 shell 程序執行管線最後一段（包含 `cd`、`export`、變數指派、`read`、`{ ... }`、`while read ...` 與函式呼叫），並於恢復 `fd 0`/`fd 1` 後回收上游子程序，與 zsh `LASTPIPE` 及 `pipefail` 語意一致；最後一段為 `( ... )` 子 shell 時仍 fork 隔離不影響父 shell。
- **bash / sh dialect 維持 POSIX 子 shell 語意**：`self.opts.zsh == false` 時最後一段仍在子程序執行，保留 bash/sh 行為。
