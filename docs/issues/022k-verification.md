# 022k 相容性驗證、效能及推出

[022 總表](022-google-cli.md) · P0 · 依賴 貫穿各階段

## 範圍與設計

五個 CLI 共用的測試、量測與推出程序。

先隔離設定和本機 mock，再做原版 CLI 的雙 locale 差分測試。實際網路與寫入不得為 shadow comparison 重跑。

## 進度與限制

基線見 [BENCHMARKS.md](../../BENCHMARKS.md) 和 017。每項註明版本、未比對原因、原生與回退次數。

## 驗收

- [ ] 比對 stdout、stderr、結束狀態、執行次數及副作用，C 和 en_US.UTF-8 各一次。
- [ ] 覆蓋直接、agent prefix、zsh shim、pipeline、命令替換、重導向、pipefail、訊號、下游提早結束。
- [ ] 覆蓋 PATH、wrapper、alias、function、暫時指派、RUSH_EXTERNAL、daemon 不可用與回退。
- [ ] 覆蓋 URL、標頭、分頁、401、403、429、逾時、token 與內容不入紀錄。
- [ ] 量測 CPU、wall、P50/P95、RSS、大小、外部程序數、冷熱快取與並行吞吐量。更新 BENCHMARKS.md。
- [ ] 通過 fmt、Clippy、macOS 測試、95% 行覆蓋及 Linux 建置。未跑或跳過的項目需明列。
- [ ] 依 008 試行。回退移除需 14 天未使用且經使用者同意。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- 相容性證據待補，效能尚未量測。紀錄格式見 [共同驗收](022-google-cli.md#共同驗收)。
- 下一步先建立首批命令矩陣與可重跑的量測。
