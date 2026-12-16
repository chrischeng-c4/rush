# 022h 既有登入、GKE 外掛與憑證相容

[022 總表](022-google-cli.md) · P0 · 依賴 022b、022e、022f

## 範圍與設計

Google Cloud SDK、Workspace 及 GKE 各自的登入來源。

參考 core service-auth 與 service-k8s 的到期及隔離案例。禁止把 Cloud token 送往任意叢集，不以停用 TLS 取代 CA 驗證。

## 進度與限制

區分 `rush_daemon` 與 `rush_daemon_auth`。只接受符合 SDK 形式的非互動 GKE 外掛，原生路徑不執行 kubeconfig 任意命令。Workspace 加密與服務帳戶登入仍走原版。`active_config` 只接受 4 KiB 以內的一般檔案，SDK properties 和 profile 各限 1 MiB。無法讀取、重複鍵、延續行或異常格式保留外部執行，避免讀錯身分。

## 驗收

- [ ] 區分原生、取證輔助程式與整條外部執行，量測快取冷熱及併發。
- [ ] 驗證 GKE 外掛版本、ExecCredential、到期、context、CA、代理、使用者設定和取消。
- [ ] 驗證 Workspace 加密登入、keyring、credentials file、服務帳戶、scope 與 token 更新，避免匯出長效憑證。
- [ ] 驗證不持久化明文，防止跨工具或跨帳戶越權及錯誤重試洩漏。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- `src/google/credentials.rs` 測試錯誤版本、過期、輸出上限、逾時、輔助程序退出與清理。差分腳本使用假外掛、假 token 及暫存 CA，不使用真實帳戶。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 下一步補上既有 Workspace 登入的相容驗證，持續測試不同的 GKE profile。
