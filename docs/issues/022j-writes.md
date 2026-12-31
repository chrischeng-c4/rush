# 022j 寫入、部署與 guard

[022 總表](022-google-cli.md) · P0 後續 · 依賴 022h、022i

## 範圍與設計

寫入命令、部署與互動式操作的分項驗證。

沿用路線圖規則 11。每個形式需使用者決定、一次性測試資源、guard、錯誤與副作用驗收。結果不明時禁止自動重放。

## 進度與限制

`gws` 寫入（含寄信與分享類 Discovery 方法）依 [024 階段 d](024-gws-native.md#階段-d-的實作41) 由 Rush 原生處理，使用獨立的 `gws_write` RPC 且不自動重送；其他 Google CLI（`gcloud`、`gsutil`、`kubectl`、`kustomize`）的寫入、部署或 `kubectl exec` 仍維持外部執行，沿用 shell 的 guard 規則。

## 驗收

- [x] 18 種外部登入與寫入案例用替身程式做單次執行檢查，含 `RUSH_AGENT_COMPARE=1`、失敗 exit code、stdout、stderr 及匿名 trace。未對真實環境送出操作。
- [ ] 針對 gcloud 變更、IAM、部署，gsutil 上傳、同步、刪除建立逐項測試。
- [ ] 針對 Workspace 寫入、寄信、分享與 Kubernetes apply、patch、scale、delete 分別記錄授權和測試。
- [ ] 對 kubectl exec、port-forward、kustomize edit 驗證環境、輸入輸出、取消、子程序與檔案變更。
- [ ] 驗證逾時、斷線、重複執行保護、失敗後回復與稽核隱私。

## 證據與下一步

- 參照版本見 [022 基準](022-google-cli.md#基準與移植來源)。尚未實測的版本與形式不計入已支援範圍。
- `tests/google_cli.rs` 和 `tests/google/reads.rs` 以 strict 模式及 `unsupported_login_and_writes_run_one_external_command_even_with_compare` 的替身程式驗證寫入形式不進入原生讀取路徑。
- 效能與版本紀錄見 [BENCHMARKS.md](../../BENCHMARKS.md)。
- 下一步按操作逐項確認並建立一次性資源的測試。
