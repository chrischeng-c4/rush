# 020 Claude Code 2.1.348 的外層 zsh 與內層 rush-agent 回退

**P0 · 本機候選版已修正內層路由（2026-12-16）**　基準版遇到新版包裝可能讓工作區外的直接刪除失去 Rush 的垃圾桶保護。先恢復這項保護，再減少重複啟動。一次工具請求可以記下兩次「無法辨識」和一次 `RUSH_SHIM_BYPASS=1`。隔離測試中，三筆紀錄共用一個 PID，使用者命令只執行一次。

## 候選版驗證結果

`codex/agent-pipelines` 已補上新版自測的辨識。自測成功才加入 guard 目錄，失敗仍繼續執行原命令。分類不啟動自測，影子比對不重跑自測。可移動的目標只移到獨立垃圾桶一次，受保護的目標仍回傳 126。外層 login zsh 仍可能啟動。下方表格為修正前的量測及隔離實驗。

另外發現指令替換 `$(rm ...)` 的快速路徑只處理拒絕，漏掉移到垃圾桶的判斷。候選版改用一般執行路徑。測試先以不存在的目標和無法建立的垃圾桶重現，再於新建的暫存目錄驗證實際內容可還原。一般 `rush -c`、互動模式和 Git 管理的 `git rm` 不因此改變。

## 先保留垃圾桶規則

Claude 的 `rm -f` 自測沒有檔案參數。真正的刪除請求在後面的 `eval` 裡，須保留 [Rush 的垃圾桶規則](../../README.md#guard)。這是刻意改變刪除效果的唯一例外。

現用版與本機 release 都用暫存 Git 工作區、獨立的 `RUSH_TRASH_DIR`、合成測試檔及假 `rm` 驗證。假程式區分自測和帶檔案參數的呼叫，只記錄次數。每個案例使用新的測試檔。

| 工作區外直接刪除一個測試檔 | 自測次數 | 外部假程式收到刪除請求 | 測試檔結果 |
|---|---:|---:|---|
| 2.1.347 式的可讀性檢查 | 0 | 0 | Rush 移到獨立垃圾桶，內容完整 |
| 2.1.348 式的執行自測 | 1 | 1 | 假程式保留原檔，Rush 沒有移到垃圾桶 |

兩種情況的結束狀態都是 0。只比對狀態會漏掉保護失效。實驗確認新版回退讓外部程式收到請求，沒有執行真正的刪除程式，無法據此判定現場是否發生過永久刪除。

## 為何會有三筆

[GitHub #23](https://github.com/faberline/rush/issues/23) 的 [PR #26](https://github.com/faberline/rush/pull/26) 支援多行 export、舊版 rm-guard 和版本檢查。[#24](https://github.com/faberline/rush/issues/24) 的 [PR #28](https://github.com/faberline/rush/pull/28) 讓 zsh shim 也使用 Claude 的解析器。兩項均[已合併](https://github.com/faberline/rush/issues/4#issuecomment-7740059854)。下列兩層包裝需要分開測試。

| 順序 | [路由](../../src/agent.rs) | 為何回退 |
|---|---|---|
| 1 | 外層 `shims/zsh -c -l` → login zsh | Claude 先檢查或還原工作目錄，再把整段引號包住的 invocation 交給 `rush-agent`。`is_bash_invocation` 在引號裡找到 ` && pwd -P >`，但 `parse_invocation` 無法把整個外層當作內層解析。`exec_real_shell` 移除 PATH 裡的 shim 目錄並設置 bypass。 |
| 2 | `rush-agent` → `hand_over` | 內層的 `strip_rm_guard_preamble` 只接受第二項為 `test -r`。新版改為執行自測，解析在進入命令的 `guard::check` 前就回退。 |
| 3 | `shims/zsh` → 真正的 zsh | 若 `SHELL` 仍是 zsh shim 的絕對路徑，`zsh_path` 會選中它。移除 PATH 裡的目錄不影響絕對路徑。`run_shim` 看到 bypass 後直接轉交真正的 shell，避免遞迴。 |

外層有獨立的 login 與工作目錄語意。只更新內層解析器，外層仍會回退。舊版內層在同一組測試中得到一次外層回退和一次 `rush_inproc`。若只把 `SHELL` 換成 `/bin/zsh`，新版仍會回退兩次，第三筆才消失。這是隔離環境裡的對照條件，實際部署須保留呼叫者可見的環境。

## 最小差異

以下用 `D` 代指同一個絕對目錄。Claude Code 2.1.347 檢查可讀性，2.1.348 執行該目錄裡的包裝程式。兩者都先檢查可執行性，後面仍有 `/bin/sh` 檢查和條件式 PATH 設定。

```diff
- \builtin test -r D/rm
+ PATH="/bin:${PATH-}" D/rm -f >/dev/null
```

以下只用 `--agent-coverage` 分類合成輸入，不執行其中的命令。從 repo 根目錄執行，可用 `RUSH` 指定待測執行檔。調查時兩行結果依序為 `route=rush`、`route=zsh`，後者的原因是 `unknown-invocation-form`。

```sh
python3 - <<'PY'
import os, subprocess
rush = os.environ.get("RUSH", "target/release/rush")
guard = "/example/rm-guard/0123456789abcdef"
for probe in (r'\builtin test -r ' + guard + '/rm',
              r'PATH="/bin:${PATH-}" ' + guard + '/rm -f >/dev/null'):
    inv = (r'{ { \builtin test -x ' + guard + '/rm && ' + probe +
           r' && \builtin test -x /bin/sh && \builtin export PATH=' + guard + r'"${PATH:+:$PATH}"'
           r' && \builtin shopt -s checkhash; } 2>/dev/null || :; } && '
           "eval 'true' < /dev/null && pwd -P >| /example/cwd")
    data = subprocess.check_output([rush, "--agent-coverage", inv], text=True)
    print(*data.splitlines()[:2])
PY
```

## 觀察與量測

2026-12-16 台北時間 13:51:04 至 13:58:28，同一個 Hangar daemon 的 `stats.json` 增加 4,722 筆已結算呼叫，其中 1,814 筆回退（38.4%）。格式無法辨識 1,202 筆，bypass 598 筆，其餘 14 筆。

另外分開觀察程序與包裝語法，僅保留分類。一次取樣中，32 個 Claude 直屬 zsh 符合新版自測且未載入 snapshot。另外 3 個有 snapshot，沒有該自測。接著 11 秒內，9 個 Claude 子程序各自在同一個 PID 上先後執行 Rush、zsh、Rush、zsh。結束時仍可辨識包裝的 3 個都包含新版自測。另一次取樣捕捉到 5 個外層 `zsh -c -l`，都有目錄還原、`rush-agent` 和引號內的新版自測。這些樣本可能重疊，且存活時間較長的程序較容易被取樣。

當同一 PID 再次送出 start，[daemon 的 `record_start`](../../src/daemon.rs) 會先結算前一筆。`stats.json` 沒有保留完整呼叫鏈，無法用 598 筆 bypass 推算獨立請求數或實際節省量。也無法由這份統計確認每筆的 `SHELL`。計數口徑見[遙測文件](../daemon.md#interpreting-cpu-and-route-counters)。

### 隔離重現

以暫存目錄作為 HOME 及 ZDOTDIR，建立指向同一份 Rush 的 `shims/zsh` 和 `shims/rush-agent`。設定 `SHELL` 指向 zsh shim、`RUSH_LOGIN_SHELL` 指向 `/bin/zsh`，用獨立 FIFO 接收事件。外層以 `-c -l` 啟動，依 `__CLAUDE_CC_RETURN_TO` 還原目錄並取消該變數，再呼叫 prefix。內層假程式只驗證參數、記錄次數與回傳狀態，沒有刪除檔案。

現用版和本機 release 各驗證 192 組。下表四種路徑分別搭配兩種 locale、三種回程目錄（相同、不同、不存在）、新舊包裝、自測回傳 0 或 7、命令成功或失敗。合成命令不讀取 `SHELL`。四種路徑的輸出、錯誤、狀態、PATH、login 記號、工作目錄回寫和執行次數一致。完整路徑的新版案例每份執行檔各 24 組，全部在同一 PID 收到兩次格式無法辨識和一次 bypass，自測與命令各執行一次。

### CPU 對照

計時使用 macOS arm64、Hangar 當時指向的 Rush 0.2.0（SHA-256 `367d1c660bfe6ed04fb0362723cdd7b4f0587540b38d4cdd9705602ae2ea0391`）。固定 `true`、C locale、空白使用者設定、無 snapshot、login zsh、目錄還原、單行 export 加換行結尾、成功的假自測程式和獨立 telemetry FIFO。每組每輪預熱 4 次，單路隨機交錯 2 輪各 48 次。用 `wait4` 加總 user 和 system CPU，經過時間從啟動到 wait 返回。未計常駐 daemon，吞吐量為單路每秒完成數。

| 對照條件 | 平均 CPU ms | 平均經過 ms | p95 經過 ms | 次／秒 |
|---|---:|---:|---:|---:|
| 完整三筆回退 | 16.11 | 53.15 | 109.52 | 18.81 |
| 內層直接交給真正的 zsh | 13.95 | 46.58 | 97.51 | 21.47 |
| 外層直接啟動 login zsh | 14.03 | 44.20 | 103.48 | 22.63 |
| 兩處都直接交給 zsh，仍執行 rush-agent | 12.06 | 37.36 | 50.50 | 26.77 |

內層對照使用 `SHELL=/bin/zsh`，外層對照預先模擬 shim 移除 PATH 項目與設置 bypass 的效果。四組都保留 login zsh 和自測。只省去最後一次進入 shim 的 CPU 差距兩輪各為 2.10、2.23 ms。若有十萬次同型請求，按平均差距估計約 216 CPU 秒，尚須扣掉修正本身的成本。這組數據只量啟動路徑，無法預測實際 agent 的併發吞吐量。

### 早期隔離副本的修正實驗

原型只擴充內層解析器。它核對 `rm-guard/<id>/rm`、自測與匯出的目錄一致，保留目錄還原、login zsh 及自測的條件與重導。分類時不啟動自測，影子比對也不重跑它。完整包裝仍有一筆外層回退。新版合成案例中，自測一次，工作區外的檔案移入獨立垃圾桶，外部假程式沒有收到刪除請求。受保護目標回傳 126，內容不變。其他未知包裝仍需要逐一驗證。

另用相同的合成輸入與環境，交錯比較本機 release（SHA-256 前 12 碼 `32ead582d1ea`）與隔離副本（`65c0a5acaad8`）。每版每種負載 2 輪各 64 次。兩版都使用相同的 `SHELL`，保留實際 shim 和外層 login 啟動流程。完整包裝組以 `true` 量固定成本，對照組的短 prefix 省略 rm-guard 與外層。

| 負載 | 平均 CPU ms | 平均經過 ms | p95 經過 ms | 單路次／秒 |
|---|---:|---:|---:|---:|
| 完整包裝，原版 | 16.12 | 50.14 | 114.73 | 19.94 |
| 完整包裝，原型 | 10.64 | 34.67 | 60.61 | 28.84 |
| 短 prefix，原版 | 1.96 | 5.20 | 6.97 | 192.29 |
| 短 prefix，原型 | 1.98 | 6.04 | 9.55 | 165.66 |

完整包裝兩輪平均分別省 5.21 和 5.75 ms CPU，合計每次平均省 **5.48 ms（34%）**。這已包含減少重複進入 shim 的效果，不能再加上前一組的 2.16 ms。短 prefix 這輪較慢，改用同一目錄直接啟動兩版再各測 192 次，CPU 差值反向，經過時間差縮至 0.10 ms。短指令效益無法確定。整機淨節省需另量實際流量、共用路徑與 daemon 成本。

## 原驗收計畫

優先加上上述回歸案例。新版自測與使用者命令要分開判斷。可移到垃圾桶的目標應能還原，原本應拒絕的目標仍拒絕。無法確保安全時，不能把需要 Rush 執行階段檢查的刪除交給外部程式。

1. 先為 [prefix](../../tests/agent_prefix.rs) 與 [shim](../../tests/multi_agent_shims.rs) 補回歸測試。分別測內層、帶目錄還原的外層與兩者組合，包含無 snapshot、前置 export、單引號、多行命令和不支援的變體。
2. 若已在 bypass 狀態且能證明目標為自己的 shim，評估直接轉交既定的真正 shell。保留自訂 `SHELL`、`RUSH_LOGIN_SHELL`、flags、PATH、login 設定、目錄和防遞迴語意。無法確認時沿用原路由。
3. 保留新版自測的短路條件、暫時 PATH、輸出重導及失敗行為。用假程式驗證自測成功才加入 guard 目錄，失敗時繼續執行但不加入。禁止把執行結果簡化成 `test -r`，也不要在分類時執行自測。確認 Rush 的 guard 仍檢查可接手的命令，無法證明相容的形式交給原 shell。
4. 用 C 和 en_US.UTF-8 比對 stdout、stderr、狀態、工作目錄回寫與副作用次數。對照同一份 release 負載，依[效能原則](../performance.md)重新量 CPU，另測不涉及此包裝的常見命令。
