# 012 `gh` 基礎：HTTPS、登入、JSON 輸出

- 狀態：基礎已完成（`rush --daemon` 的 HTTPS、既有登入、`--json` 與 `--jq` 子集；`--template` 未實作）。完整範圍見 [026](026-gh-glab-native.md)，進度見 [#122](https://github.com/chrischeng-c4/rush/issues/122)
- 優先級：P1
- 依賴：D4（HTTPS 做法）、D5（登入來源）、010（in-process 的安全）。`--jq` 依賴 [006](006-jq-subset.md) 的 jq 子集，或另由使用者決定。

## 問題

`gh` 是 agent 最常用的外部程式之一（29,580 次，2026-12-13）。每次啟動的 CPU 約 54.4 ms（`gh --version`，中位數，load average 約 20），是 `git`（8.4 ms）的六倍以上。`gh pr list --limit 5` 的 CPU 是 88.8 ms，wall time 是 546.1 ms，大部分是網路。

rush 目前只依賴 `libc`，沒有 HTTPS 能力。所以在 rush 內執行任何 `gh` 讀取命令之前，要先有：

1. HTTPS 請求（D4）。
2. 讀取既有登入（D5）。
3. `gh` 的輸出格式：預設格式、`--json`、`--jq`、`--template`。

## 範圍

1. **HTTPS**：依 D4 的決定實作。請求要支援 GitHub 的 API 主機，並支援代理設定與憑證的行為與 `gh` 相同（以 `gh` 的實際行為為準）。
2. **登入**：依 D5 的決定讀取既有登入。決定之前的規則：只使用既有登入；不印出、不儲存、不寫入 trace 任何 token。
3. **輸出格式**：
   - 輸出到終端機時與不輸出到終端機時，`gh` 的格式不同（終端機有表格與顏色；非終端機是純文字）。agent 的 stdout 通常不是終端機，所以先做非終端機的格式，並確認終端機的格式交給 `gh`（回退）。
   - `--json <欄位>`、`--jq <表達式>`、`--template <模板>`。`--jq` 需要 jq 的表達式；只接手 [006](006-jq-subset.md) 的子集，其餘交給 `gh`。
4. **API 的基礎行為**：分頁（`--paginate`）、速率限制的回應（HTTP 403／429 與 `Retry-After`）、錯誤訊息的文字與結束狀態。

## 不在範圍

- 寫入的 API 方法（POST、PATCH、PUT、DELETE）。那是 [016](016-gh-writes.md)。
- 各個讀取命令（`issue view`、`pr view` 等）。那是 [013](013-gh-read-commands.md)。
- 其他 `gh` 子命令（`auth`、`repo`、`release` 等）。依使用量在之後決定。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] D4 與 D5 的決定寫入路線圖第 7 節。
- [ ] 測試用本機的假伺服器（localhost，錄製的回應）驗證請求的方法、路徑、標頭與分頁。測試不呼叫真正的 GitHub。
- [ ] 真正的 GitHub 只做唯讀抽查，並記錄在本 issue（不記錄 token）。
- [ ] 非終端機的輸出與 `gh` 相同（stdout、stderr、結束狀態），C 與 en_US.UTF-8 各一次。
- [ ] 登入的測試：token 不出現在 stdout 以外的任何地方（錯誤訊息、trace、除錯輸出）。用含有假 token 的測試來驗證。
- [ ] 量測：`gh --version` 與 rush 內的 CPU 差值寫入 BENCHMARKS.md（若已實作）。
- [ ] `RUSH_EXTERNAL=1` 與 `RUSH_TOOL_STRICT=1` 的行為符合 010 的規則。

## 風險

- TLS 與憑證：錯誤的做法會讓請求在某些網路下失敗，或接受不該接受的憑證。
- `--jq` 的表達式若超出子集，必須交給 `gh`，不能在 rush 內給出不同的結果。
- `gh` 版本不同，輸出格式與 API 路徑可能不同。要記錄測試用的 `gh` 版本。
- token 是最敏感的資料。任何 log、trace、錯誤訊息都不得包含 token。
- `gh` 的 `GH_HOST` 等環境變數要與 `gh` 的行為相同，否則請求會打到錯誤的主機。
