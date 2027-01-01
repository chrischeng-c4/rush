# Rush 開發指引

Rush 優先服務高併發的 coding agent，也供人直接操作。修改共用程式碼時，先檢查對 agent 每次呼叫的影響。

## 每次改動的順序

依序完成，前一步完成才進下一步（維護者 2026-12-19 決定，見 [#102](https://github.com/chrischeng-c4/rush/issues/102)）。

1. **Epic 和 sub-issue。** 每次迭代有一個 epic，寫目標、範圍和順序；各項工作是它的 sub-issue，寫可以測試的驗收條件。先找現有的 epic 和 issue，不要重複開。單一錯誤修正歸到長期的 epic（目前是 #101），不必各開一個。
2. **Docs。** 更新 `docs/*`：架構、規格、用法和重要決定的理由。報告和討論草稿也放在 `docs/`，不放 Claude Docs 或 Google Docs。程式改動讓文件變錯時，同一個 PR 修正。
3. **Claude Design。** 使用者看得到的改動（例如 REPL 提示列、配色、補全畫面），更新畫布 `Rush Design`，由維護者確認設計。沒有可見效果的改動略過，並在 PR 說明。
4. **TDD。** 先寫測試，執行確認它因為行為缺少而失敗，提交測試，再寫程式讓測試通過。不得為了通過而削弱或刪除測試。純文件改動沒有行為變化，不需要 TDD。
5. **Review。** 由沒有寫這份程式的人或 session 審查 diff、測試和前面各步。問題修完後才算通過。純文件改動也要審查。
6. **Merge。** 必要的檢查和 review 都通過後才合併。合併依該議題的權限約定處理，不得為了合併而繞過檢查。

## P0 · Agent 執行

- **先減少整條命令回退到 zsh、bash、sh。** Rush 負責 shell 語意。大型 CLI、複雜或低頻的形式可依 `PATH` 直接執行原程式。分開記錄外部工具執行與 shell 回退，勿為追求內建率重寫整套 CLI。例外是使用者指定完整原生支援的 CLI（含登入與寫入）：`gws`（見 [024](docs/issues/024-gws-native.md)）、`gh` 與 `glab`（2026-12-20 決定，沒有安裝原版也能使用，見 [026](docs/issues/026-gh-glab-native.md)）、`lighthouse`（2026-12-20 決定，完整版含效能分數，沒有 Node.js 也能使用，仍需已安裝的 Chrome，見 [027](docs/issues/027-lighthouse-native.md)）、`git`（2026-12-23 決定，分階段進行，最後不必安裝官方 git，見 [028](docs/issues/028-git-native.md)），以及 `gcloud`（2027-01-01 決定，分階段進行，見 [040](docs/issues/040-gcloud-native.md)）。目標是裝了 Rush 之後，`git`、`gh`、`glab`、`gcloud`、`gws` 都不用再裝。
- 優先支援能串接的 `find`、`grep`、glob、`xargs`、`jq`。測整條管線，涵蓋特殊檔名、空輸入、上游失敗、`pipefail`、下游提前結束及外部工具混用。核對 snapshot 函式與原始命令的差別。
- **管線優先整條合併，保留必要的邊界。** 同一條管線可以有多組。下游不支援時保留已完成的結果，禁止重跑上游。測實際執行次數、串流、`pipefail`、SIGPIPE、zsh 最後一段和終端輸出。驗證見 [023](docs/issues/023-partial-pipeline-fusion.md)。
- 量測涉及 [daemon](docs/daemon.md) 時，計入服務端 CPU，分開記錄遙測與實際執行工作的位置。
- 維持原有的呼叫方式。對照目標 shell 或工具，檢查 stdout、stderr、結束狀態、工作目錄和副作用。保留 guard 與必要的 fallback。寫入、刪除或對外送出的操作不得為比對而重跑。
- **錯誤訊息先保留可用的資訊。** 預設比對原始 stderr。可為 Rush 產生的錯誤另測[結構化格式](docs/issues/022-agent-diagnostics.md)，保留控制流程、狀態、重導、工具訊息與 guard。用首次修正成功率和額外呼叫數評估，不假定 JSON 一定比較好。
- **刪除已改為與 zsh 一致，不再移到垃圾桶（維護者 2026-12-31 決定，[#330](https://github.com/chrischeng-c4/rush/issues/330)）。** 理由：垃圾桶不釋放磁碟空間且持續造成困擾；代價：刪錯無法從垃圾桶救回。保留 agent guard 對受保護目標（家目錄本身、Git 專案根目錄、包含家目錄或 Git 專案根目錄的資料夾如 `~/Repos`、系統路徑、`~/.Trash` 內容、`.` 與 `..` 等）的拒絕規則，以及 `find -delete`、`sudo`、`git reset --hard`、`git clean -f` 等限制。維護者 2027-01-01 另決定：目前工作區「裡面」的子資料夾若含有其他 Git 根目錄（如建置工具下載的原始碼、submodule）維持放行，已知代價是工作區內未推送的獨立 clone 會直接刪除而救不回來；設計見 [039](docs/issues/039-guard-delete-contains-protected.md)。測試刪除時只能在測試自建的暫存目錄內執行，並將 `HOME` 指向暫存目錄，用假程式驗證執行次數。`RUSH_TRASH_DIR` 與 `RUSH_GUARD_TRASH` 已移除。改 prefix 或 shim 時，分開測 [Claude 的無目標自測與真正的刪除請求](docs/issues/020-claude-prefix-fallbacks.md)。
- **Agent 每次呼叫的 REPL 工作量應為零。** 在[入口](src/main.rs)與 [agent 路由](src/agent.rs)維持分流。`-c`、`rush-agent` / `--agent-prefix`、shell shim 和非互動腳本即使繼承 TTY 或 `RUSH_UI=compact`，也不要為介面讀歷史、查分支、掃補全候選或輸出控制序列。
- 檢查初始化、記憶體配置、檔案查詢、子程序、回退與遙測的成本。以**同一期間受影響的呼叫次數 × 每次平均可省的 CPU 時間**估算收益，扣掉其他路徑增加的成本。新增內建工具前，先和直接執行原程式比較，評估開發、相容性測試與長期維護的投入。
- 比較相同工作量的 release 版，分開報告 CPU time、實際經過時間和吞吐量。註明實際執行檔、負載和樣本數。把估算與實測分開，別用命中率代替 CPU 節省量。

## P1 · 人類 REPL

- 以好用為主。保留有助於選擇與修正指令的配色、補全和歷史建議。只在互動路徑按需計算，閒置時等待輸入或視窗事件。
- 改動[行編輯器](src/editor.rs)或[提示列](src/interactive.rs)時，在 PTY 確認游標、中文寬字元、窄視窗、取消後還原草稿，以及「填入」和「執行」的差別。保留自訂提示列與終端整合。

## 依改動選擇驗證

- 工作的先後次序見 [GitHub #4](https://github.com/chrischeng-c4/rush/issues/4)，每次改動的步驟見上文「每次改動的順序」。核對議題的進度留言和已合併 PR。合併、發布與關閉議題依該議題的權限約定處理。
- Agent 路由與 guard 可跑 `cargo test --locked --test agent_prefix --test multi_agent_shims --test agent_guard`。管線、snapshot 和訊息可跑 `cargo test --locked --test partial_fusion --test agent_pipelines --test agent_find --test claude_rm_probe --test agent_diagnostics`，再選對應工具的比對測試。
- REPL 與終端整合可跑 `cargo test --locked --test editor_interactive --test osc133 --test features`。修改共用入口時，兩條路徑都驗證。
- [macOS CI](.github/workflows/ci.yml) 以 `cargo test --locked --no-fail-fast` 執行全部測試。CI 不檢查行覆蓋率門檻（維護者決定，2026-12-19，見 [#84](https://github.com/chrischeng-c4/rush/issues/84)）。agent 路由命中率另行計算。
- 效能比較與案例見[效能與互動設計原則](docs/performance.md)。既有的相容性、回退和相依套件決策見[路線圖](docs/roadmap.md)。
