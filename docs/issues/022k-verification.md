# 022k 相容性驗證、效能及推出

[022 總表](022-google-cli.md) · P0 · 依賴 貫穿各階段

## 範圍與設計

五個 CLI 共用的測試、量測與推出程序。

先隔離設定和本機 mock，再做原版 CLI 的雙 locale 差分測試。實際網路與寫入不得為 shadow comparison 重跑。

## 進度與限制

差分腳本分開執行原版與 Rush，僅使用本機假資料。常駐 daemon CPU 必須和單次 CLI 啟動成本分開解讀。

## 驗收

- [x] 比對 stdout、stderr、結束狀態、執行次數及副作用，C 和 en_US.UTF-8 各一次。
- [x] 覆蓋直接、agent prefix、zsh shim、pipeline、命令替換、重導向、pipefail、訊號、下游提早結束。
- [x] 覆蓋 PATH、wrapper、alias、function、暫時指派、RUSH_EXTERNAL、daemon 不可用與回退。
- [x] 覆蓋 URL、標頭、分頁、401、403、429、逾時、token 與內容不入紀錄。
- [ ] 量測 CPU、wall、P50/P95、RSS、大小、外部程序數、冷熱快取與並行吞吐量。更新 BENCHMARKS.md。
- [x] 通過 fmt、Clippy、macOS 測試、95% 行覆蓋及 Linux 建置。未跑或跳過的項目需明列。
- [ ] 依 008 試行。回退移除需 14 天未使用且經使用者同意。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- `cargo test --test google_cli --test gcloud_parity --test form_coverage`、`python3 scripts/google-cli-parity.py`。未修改的 4e6549d 在本機 95% 門檻下量得 94.78%。
- 首批檢查點使用 `cargo llvm-cov --locked --no-fail-fast --fail-under-lines 95`。302 項通過，0 失敗，2 項原有的 `#[ignore]` 壓力測試未納入（search_matrix、many_random_commands），行覆蓋率 95.01%。加入 Workspace 和 Cloud 資源與格式後重跑為 314 項通過，0 失敗，95.04%。加入 Kubernetes 表格、patch 與 generator 後通過 332 項，0 失敗，95.09%。加入分段 download、Workspace 格式與設定檔防護後通過 343 項，0 失敗，95.09%。另已通過 fmt、Clippy 和 `x86_64-unknown-linux-musl` 全目標交叉建置。Linux 沒有執行網路測試。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 下一步完成 release 基準與 rollout 檢查。
