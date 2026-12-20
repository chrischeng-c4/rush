# 018 `glab`

**2026-12-20**　維護者決定 `glab` 100% 原生支援。本文件是第一批實作的紀錄；完整範圍見 [026](026-gh-glab-native.md)，進度見 [#122](https://github.com/chrischeng-c4/rush/issues/122)。

- 狀態：部分形式已完成（`src/glab.rs` + `rush --daemon` `glab_read`/`glab_write` + guard，`tests/glab_parity.rs`）
- 優先級：P3
- 依賴：012（HTTPS 與 API 的基礎）、D5（登入來源）

## 問題

2026-12-13 的 14 天量測中，`glab` 的使用次數是 **0**。所以目前沒有可以量的使用形式，也沒有可以估計的 CPU 節省。

路線圖第 0 節把 `glab` 列為要替換的對象，但依使用量排在最後（階段 7）。

## 範圍

已實作：`api`、`mr view`／`list`／`create`／`merge`、`issue view`／`list`／`create`／`close`／`note` 的部分形式。

原本的開始條件（14 天 trace 出現使用後才寫範圍）已不適用；`glab` 的全部指令在 [026](026-gh-glab-native.md) 的範圍內，排在 `gh` 之後。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] 出現使用後，本 issue 寫入形式清單與量測。
- [ ] 每個接手的形式，與 `glab` 比對 stdout、stderr、結束狀態。
- [ ] 每個寫入的形式有使用者決定與測試（同 016）。

## 風險

- 使用量很低，缺少真實案例；以原版對照測試代替。
- 與 `gh` 的 HTTPS 與登入相同（012、D5）；重複實作要避免。
