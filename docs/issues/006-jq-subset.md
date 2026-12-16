# 006 `jq` 子集

- 狀態：已完成（`src/jq.rs`、`src/tools.rs`、`src/gh.rs`、`tests/jq_parity.rs`）
- 優先級：P2
- 依賴：008、010

## 2026-12-16 的更新

管線相容性列為 [021](021-agent-pipelines.md) 的 P0。整套 jq 語言不需要重寫。候選版以同一個位元組流解析多個小檔案，檔案間不補換行。合計輸入或暫存輸出超過 1 MiB、混合標準輸入、非一般檔案、開檔或處理失敗時，在輸出前交給原生 jq。單一輸入需要原生 jq 判定版本相關錯誤時，已讀資料由獨立描述符交接，避免同時塞滿輸入和輸出 pipe。工具原有診斷不受 [022](022-agent-diagnostics.md) 的格式設定影響。

## 原始問題

`jq` 出現 1447 次（2026-12-13，rush:console），每次都由外部程式執行。`jq` 的語法很大，完整實作不在計畫內。但 agent 常用的是少數固定的查詢。

## 範圍

與 005 相同的方法：

1. 只依形狀歸類（不記錄指令文字）：例如取出一個欄位 `.key`、取出陣列元素、`-r` 原始字串輸出、`-c` 單行輸出、`length`。
2. 只接手被證明的形狀；其他一律交給 `/usr/bin/jq` 或安裝的 `jq`。
3. 先以 JSON 的解析與輸出格式為重點：空白、Unicode 跳脫、數字格式（`1.0` 與 `1`）、鍵的順序必須與 `jq` 相同。

## 不在範圍

- 完整的 `jq` 語言（函式、`reduce`、`if`、`try`、模組）。
- 任何形式的 `--arg`、`--argjson`、`--slurp`、`--stream`，除非在形狀清單中被證明。
- `jq` 的 `@base64` 等格式化函式。

## 驗收條件

- [x] 不需要任何設定，且 agent 寫的命令不因此改變。
- [x] 形狀清單，每條附一個匿名例子（不含真實資料）。
- [x] 每個接手的形狀，與 `jq` 比對 stdout、stderr、結束狀態，包含：JSON 解析錯誤、缺少的鍵（`null`）、數字格式、Unicode、深層巢狀。
- [x] 形狀以外的輸入（例如 `--stream`）交給 `jq`，且結果相同。
- [x] 量測：每個形狀的 CPU 差值寫入 BENCHMARKS.md。

## 已接手形狀清單（匿名例子）

- 旗標：`-r` / `--raw-output`、`-c` / `--compact-output`、`-e` / `--exit-status`、`-n` / `--null-input`、`-S` / `--sort-keys`、合併短旗標（如 `-rc`、`-re`、`-Sc`）與 `--`。
- 過濾器：`jq '.'`、`jq '.key'`、`jq '."key"'`、`jq '.["key"]'`、`jq '.a.b.c'`、`jq '.[0]'`、`jq '.[-1]'`、`jq '.[1:3]'`、`jq '.[]'`、`jq '.items[] | .name'`、`jq 'length'`、`jq 'keys'`、`jq 'keys_unsorted'`、`jq 'values'`、`jq 'type'`、`jq 'empty'`、`jq 'select(.n >= 1)'`、`jq 'map(.id)'`、`jq '[.items[].id]'`、`jq '{id: .id, name: .name}'`、`jq 'first'`、`jq 'last'`、`jq 'reverse'`、`jq 'unique'`、`jq 'add'`、`jq 'has("k")'`、`jq 'not'`、`jq '.a // "fallback"'`、`jq '.missing?'`、`jq '.a and .b'`、`jq '.a or .b'`。
- `gh --jq` / `-q` 整合：`gh issue list --json number,title --jq '.[].number'`、`gh api /repos/o/r --jq '.default_branch'`。
- 其餘（如 `--stream`、`-s`/`--slurp`、`--arg`、`reduce`、`if`、`def`、`@base64`、TTY stdout）透明回退系統 `jq`。

## 風險

- JSON 的數字精度：`jq` 1.7 以後的數字格式要與版本對齊。版本不同時，接手必須停用。
- 解析大型 JSON 時的記憶體（見 010）。
- 「形狀」清單若寫得太寬，會有無法證明的差異。寧可少接手。
