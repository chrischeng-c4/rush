# 013 `gh` 讀取命令

**2026-12-20**　維護者決定 `gh` 100% 原生支援。本文件是第一批實作的紀錄；完整範圍見 [026](026-gh-glab-native.md)，進度見 [#122](https://github.com/chrischeng-c4/rush/issues/122)。

- 狀態：部分形式已完成（`src/gh.rs`：`api` 讀取、`issue view`／`list`、`pr view`／`list`／`checks`／`diff`；`run view`／`list`／`watch` 未實作）
- 優先級：P1
- 依賴：[012](012-gh-foundation.md)

## 問題

agent 用到的 `gh` 讀取命令（2026-12-13，rush:console，`gh` 共 29,580 次）：

| 命令 | 占 `gh` 的比例 |
|---|---:|
| `issue view` | 22% |
| `api`（讀取，比例未拆分寫入與讀取，見風險） | 18% |
| `pr view` | 9% |
| `pr checks` | 9% |
| `issue list` | 9% |
| `run view` | 5% |
| `run list` | 3% |
| `pr list` | 3% |
| `pr diff` | 1% |
| `run watch` | 1% |

`pr list --limit 5` 的 CPU 是 88.8 ms，wall 546.1 ms。大部分的 wall time 是網路。

## 範圍

每個命令各自一個形式清單，只接手被證明的形式。依 012 的 HTTPS、登入與輸出。

1. `issue view`、`issue list`、`pr view`、`pr list`、`pr diff`。
2. `pr checks`、`run view`、`run list`。
3. `api`：只接手 GET（與等價的讀取）；`-X`、`--method` 非 GET 的，交給 016 或 `gh`（回退）。
4. `run watch`：輪詢的行為（間隔、結束條件、Ctrl-C）要與 `gh` 相同；若無法證明，維持回退。

## 不在範圍

- 寫入命令（`issue comment`、`pr create` 等）。那是 [016](016-gh-writes.md)。
- 沒有出現在使用清單中的子命令（2026-12-20 起由 [026](026-gh-glab-native.md) 涵蓋）。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] 每個命令的形式清單，附一個匿名的例子（不含真實的 repo 名稱與內容）。
- [ ] 每個接手的形式，用 012 的假伺服器比對 stdout、stderr、結束狀態，與 `gh` 在同一份錄製回應上的結果相同。
- [ ] 分頁：假伺服器回傳多頁的測試，結果與 `gh` 相同。
- [ ] GraphQL：`gh api graphql` 的請求是 POST，但查詢本身可能是唯讀的。只有在能確定操作是 `query`（不是 `mutation`）時才接手；無法確定時交給 `gh`（回退）。
- [ ] `RUSH_TOOL_STRICT=1` 下，接手的形式不印出 `not an in-process form`。
- [ ] 量測：每個命令的 CPU 差值寫入 BENCHMARKS.md。

## 風險

- **`api` 的寫入與讀取混在一起**：`gh api` 的預設方法是 GET，但 `-f`、`-F`、`--input` 會改成 POST。接手前要確認方法，不能只看命令名稱。
- **GraphQL 的 mutation**：`gh api graphql` 用 POST 傳送；以 POST 判斷是寫入是錯的，要解析操作類型。
- **`run watch` 的輪詢**：時間與中斷行為若不同，agent 會等太久或太早結束。
- **速率限制**：假伺服器無法重現所有速率限制情況；要在文件中寫明哪些情況已測試。
- **輸出的細節**：非終端機的格式、欄位寬度、時間格式（時區與 locale）要與 `gh` 相同。
