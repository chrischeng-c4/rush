# 022h 既有登入、GKE 外掛與憑證相容

[022 總表](022-google-cli.md) · P0 · 依賴 022b、022e、022f

## 範圍與設計

Google Cloud SDK、Workspace 及 GKE 各自的登入來源。

參考 core service-auth 與 service-k8s 的到期及隔離案例。禁止把 Cloud token 送往任意叢集，不以停用 TLS 取代 CA 驗證。

## 進度與限制

區分 `rush_daemon` 與 `rush_daemon_auth`。只在 macOS 接受符合 SDK 形式的非互動 GKE 外掛，原生路徑不執行 kubeconfig 任意命令。Workspace 加密與服務帳戶登入仍走原版。`active_config` 只接受 4 KiB 以內的一般檔案，SDK properties 和 profile 各限 1 MiB。無法讀取、重複鍵、延續行或異常格式保留外部執行，避免讀錯身分。

## 驗收

- [x] 區分原生、取證輔助程式與整條外部執行，量測快取冷熱及併發。
- [x] 以假 GKE 外掛驗證 v1、v1beta1 ExecCredential、到期、context、CA、代理、使用者設定和取消。真實 GKE 工作階段未試行。
- [ ] 驗證 Workspace 加密登入、keyring、credentials file、服務帳戶、scope 與 token 更新，避免匯出長效憑證。
- [x] 目前原生子集測試不持久化明文、跨帳戶及跨工具隔離，遮蔽 API 反射的 token。
- [x] 測試呼叫端與 daemon 自訂 proxy、CA 以及暫時 `RUSH_DAEMON_DIR` 和 `TMPDIR`。自訂網路設定保留上游。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- `src/google/credentials.rs` 測試錯誤版本、過期、輸出上限、逾時、輔助程序退出與清理。差分腳本使用假外掛、假 token 及暫存 CA，不使用真實帳戶。`one_sdk_helper_per_profile_across_concurrent_commands` 驗證 8 個相同身分的併發請求僅啟動 1 次取證，變更帳戶或設定後重新取證。
- `ctrl_c_during_gke_login_stops_the_group_before_discovery` 在獨立程序群組模擬登入時的 Ctrl-C。確認假外掛停止，沒有重複取證或發出 API 請求。
- `gws auth --help` 在 0.22.5 提供 login、setup、status、export、logout。沒有獨立取得短效 access token 的子命令，Rush 不執行 `auth export`。`unsupported_login_and_writes_run_one_external_command_even_with_compare` 驗證未提供明確 token 時啟動原版一次，測試用加密檔和快取維持不變。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 原版對合成 401 的重試次數另見 [022k](022k-verification.md#api-錯誤與空清單)。呼叫端明確指定的 token 被拒時不重送，也不換用其他身分。若被拒的是 daemon 的 gcloud RAM 快取，才按同一設定與帳戶嘗試更新一次。
- 下一步補上既有 Workspace 登入的相容驗證，持續測試不同的 GKE profile。
