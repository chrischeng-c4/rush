# 003e 最後一段改變 shell，與 hooks 和 status line

- 狀態：未開始
- 優先級：P1
- 依賴：001、011

## 問題

**最後一段改變 shell**：pipeline 的最後一段是會改變 shell 狀態的命令（例如 `cd`、`export`）時，交給 zsh。占全部 call 的 0.1%（約 7 筆，2026-12-13）。路由規則目前把這類 pipeline 交給 zsh。

**hooks 與 status line**：Claude Code 的 hook 指令與 status line 目前用 `/bin/sh` 執行（BENCHMARKS.md 與 README 有相關說明）。這些不在 agent 的 Bash call 裡，但要替換 zsh 時，它們的啟動成本與結果也要量。

## 範圍

1. **最後一段改變 shell**：確認這類命令（`cd`、`export`）在 rush 內保持相同結果，包括 `cd` 後的目錄、`export` 後的變數，以及 pipeline 中最後一段的子 shell 行為。確認之後才接手；否則維持 zsh。
2. **hooks 與 status line**：**先量測**。量出它們目前用 `/bin/sh` 的啟動成本與次數，再決定是否改用 rush。量測前不改變行為。
3. 量測的結論寫進本 issue，之後才開新的實作議題。

## 不在範圍

- Claude Code 的 hook 設定與 status line 的設定（由使用者自己改，見 008 的不在範圍）。
- `/bin/sh` 本身（不替換）。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] `cd`、`export` 的接手（若有）：pipeline 最後一段的結果與 zsh 相同，包括目前目錄與變數。
- [ ] hooks 與 status line 的量測結論寫入本 issue：次數、CPU、目前的 shell。
- [ ] 用 001 的模式重算：最後一段改變 shell 的次數降到 0，或寫明每個回退的理由。

## 風險

- `cd` 與 `export` 的副作用若在子 shell 中執行，結果會不同。
- hooks 與 status line 在 Claude Code 的呼叫環境中執行，量測要用同樣的環境。
