# 022h 既有登入、GKE 外掛與憑證相容

[022 總表](022-google-cli.md) · P0 · 依賴 022b、022e、022f

## 範圍與設計

Google Cloud SDK、Workspace 及 GKE 各自的登入來源。

參考 core service-auth 與 service-k8s 的到期及隔離案例。禁止把 Cloud token 送往任意叢集，不以停用 TLS 取代 CA 驗證。

## 進度與限制

首批沿用顯式 token 與 gcloud 取證。其他來源尚未驗證前執行原 CLI。

## 驗收

- [ ] 區分原生、取證輔助程式與整條外部執行，量測快取冷熱及併發。
- [ ] 驗證 GKE 外掛版本、ExecCredential、到期、context、CA、代理、使用者設定和取消。
- [ ] 驗證 Workspace 加密登入、keyring、credentials file、服務帳戶、scope 與 token 更新，避免匯出長效憑證。
- [ ] 驗證不持久化明文，防止跨工具或跨帳戶越權及錯誤重試洩漏。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- 相容性證據待補，效能尚未量測。紀錄格式見 [共同驗收](022-google-cli.md#共同驗收)。
- 下一步先建立多帳戶、設定切換、失效和假外掛測試。
