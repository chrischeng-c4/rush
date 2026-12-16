# 022a 指令分類、路由與基準量測

[022 總表](022-google-cli.md) · P0 · 依賴 001、017

## 範圍與設計

五個 CLI、agent prefix、zsh shim、直接執行與命令替換。

共用無 I/O 的形式判斷。靜態候選與實際路由分開統計，參數值、資源名和任意旗標不進入統計。

## 進度與限制

017 的 gcloud 分類器只檢查部分位置參數。get 別名與取證漏算，describe 和非 JSON 的 list 高估。

## 驗收

- [ ] 五個名稱、子命令與已驗證旗標列入匿名形式，動態值保守分類。
- [ ] 修正 gcloud config get、auth print-access-token、describe 與 list 的分類。
- [ ] 一般命令、$(...)、管線和重導向共用路由。command、互動模式、PATH wrapper、函式、alias 及 RUSH_EXTERNAL=1 保留原語意。
- [ ] 空 PATH、替身程式計數、RUSH_TOOL_STRICT 與 telemetry 驗明實際路由。記錄新舊 release 基準。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- 相容性證據待補，效能尚未量測。紀錄格式見 [共同驗收](022-google-cli.md#共同驗收)。
- 下一步先同步修正分類與命令替換對原生路徑的選擇。
