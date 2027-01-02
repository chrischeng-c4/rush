# 020 Claude Code 2.1.348 的外層 zsh 與內層 rush-agent 回退

> **規則更新（2026-12-31，[#330](https://github.com/chrischeng-c4/rush/issues/330)）：** 本文件紀錄的是 2026-12-16 的修正與量測；維護者已決定移除垃圾桶規則，`rm`、`rmdir`、`unlink` 與 zsh 一樣直接刪除，受保護目標仍拒絕。以下歷史紀錄保留原樣。

**P0 · 已修正內層路由（2026-12-16）**　基準版遇到新版包裝可能讓工作區外的直接刪除失去 Rush 的垃圾桶保護。先恢復這項保護，再減少重複啟動。一次工具請求可以記下兩次「無法辨識」和一次 `RUSH_SHIM_BYPASS=1`。隔離測試中，三筆紀錄共用一個 PID，使用者命令只執行一次。

## 候選版驗證結果

Rush 已能辨識新版自測。自測成功才加入 guard 目錄，失敗仍繼續執行原命令。分類不啟動自測，影子比對不重跑自測。可移動的目標只移到獨立垃圾桶一次，受保護的目標仍回傳 126。外層 login zsh 仍可能啟動。下方表格為修正前的量測及隔離實驗。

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

[GitHub #23](https://github.com/chrischeng-c4/rush/issues/23) 的 [PR #26](https://github.com/chrischeng-c4/rush/pull/26) 支援多行 export、舊版 rm-guard 和版本檢查。[#24](https://github.com/chrischeng-c4/rush/issues/24) 的 [PR #28](https://github.com/chrischeng-c4/rush/pull/28) 讓 zsh shim 也使用 Claude 的解析器。兩項均[已合併](https://github.com/chrischeng-c4/rush/issues/4#issuecomment-7740059854)。下列兩層包裝需要分開測試。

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

## 2026-12-24：外層的統計與成本（[#262](https://github.com/chrischeng-c4/rush/issues/262)）

### 統計

外層以前每次都算一筆「格式無法辨識」，所以 M1 低於工具請求的命中率。現在 client 標出外層、請求和 bypass，`rush stats` 多一行 `requests`，一次請求只算一次。欄位與限制見[一次請求的紀錄](../daemon.md#records-of-one-tool-request)。M1、M2 的算法不變。

### 外層的 CPU

Claude Code 2.1.358 的外層還原工作目錄，再執行 prefix。當天取樣到的 4 個外層都是 `zsh -c`，沒有 `-l`，所以兩種都量。

條件：Apple M5 Ultra（30 核心）、macOS arm64、rush `c788608` 的 release 版、內層命令 `true`、C locale、空白的使用者設定、無 snapshot、無 rm-guard 自測、獨立的 daemon。下表五種呼叫和對照用的 `/bin/zsh -c true`（3.67、3.61 ms）隨機交錯，2 輪各 100 次，每輪先預熱 4 次。用 `wait4` 加總 user 和 system CPU。量測時電腦有其他工作，開始時 load 是 31／43／39，結束時 24／37／37，所以經過時間偏高，只適合互相比較。

| 呼叫 | 平均 CPU ms（兩輪） | 平均經過 ms（兩輪） |
|---|---:|---:|
| 完整請求：外層 shim → zsh → `rush-agent` | 9.90、10.28 | 88.0、82.6 |
| 外層直接用 `/bin/zsh`，不經過 shim | 7.28、7.30 | 72.0、53.2 |
| 完整請求，外層加 `-l` | 11.83、11.81 | 141.5、112.2 |
| 外層直接用 `/bin/zsh -l` | 8.45、8.60 | 103.1、81.4 |
| 只有 `rush-agent` | 3.48、3.41 | 39.0、28.0 |

- 省掉整個外層，每次請求最多省約 **6.6 ms** CPU（`-l` 約 8.4 ms）。其中約 2.8 ms 是 rush 的 shim 啟動一次，其餘是 zsh。
- daemon 另外每筆約用 0.15 到 0.43 ms，依當時的負載和呼叫間隔而不同。少一筆就少這些。
- 使用者的啟動檔會增加外層的成本，這裡沒有算。真正省下的量也要扣掉辨識外層的成本。
- 估算：量測當天往前 24 小時，`rush stats` 有 23,250 筆「格式無法辨識」，幾乎都是外層。以每次 6.6 ms 計算，最多約省 150 CPU 秒。同一段時間的紀錄共約 130,000 CPU 秒（含命令本身），所以約是 0.1%。
- 每次請求的等待時間也會縮短，但這次的經過時間受負載影響，要在較閒的電腦上另外量。

### 省掉外層的風險

維護者 2026-12-24 決定不省掉外層 zsh：省下的 CPU 約 0.1%，不值得承擔下列風險。以後重新考慮時，下列各項必須和現在相同：

- **啟動檔。** zsh 會讀 `.zshenv`，有 `-l` 時還會讀 `/etc/zprofile`（重排 `PATH`）、`.zprofile` 和 `.zlogin`。它們設定的變數會傳給命令。啟動檔也可能改變 `umask`、`ulimit` 或工作目錄、輸出文字，或直接 `exit`。只要有 rush 不認得的內容，就要照舊啟動 zsh。內層的 `quiet_zshenv` 只檢查 `.zshenv`。
- **工作目錄。** 目錄相同、不同、不存在、無法進入（回傳 126）四種情況，以及之後取消 `__CLAUDE_CC_RETURN_TO`。
- **外層留下的環境。** shim 會移除 `PATH` 裡的 shim 目錄，並設定 `RUSH_SHIM_BYPASS=1`。內層回退時靠它避免遞迴，命令也看得到這兩項。經過外層 zsh 的命令還會得到 `SHLVL`、`OLDPWD` 和 `_`，直接執行 `rush-agent` 則沒有。
- **bash。** 外層是 bash 時，啟動檔是 `BASH_ENV`，有 `-l` 時還有 profile 檔。這次只量 zsh。
- **辨識。** 外層的文字由 Claude Code 決定，版本更新就可能改變。不認得時必須照舊執行。
- **guard。** 目前由內層檢查請求。合併後仍要在執行前檢查同一份命令。

### 統計增加的成本

比較修改前（`8426a1e`）和修改後（`c788608`）的 release 版，兩版隨機交錯。量測時的 load 為 26／38／36 到 31／43／39。

| 呼叫 | 每版次數 | 修改前 CPU ms | 修改後 CPU ms | 成對差值 µs（± 標準誤） | daemon 每筆 µs，前 → 後 |
|---|---:|---:|---:|---:|---:|
| `rush -c 'echo hello \| wc -c'` | 1,200 | 3.103 | 3.133 | +29 ± 25 | 425 → 430 |
| 只有 `rush-agent` | 1,200 | 3.415 | 3.397 | −18 ± 26 | 272 → 273 |
| 完整請求 | 400 | 10.213 | 10.209 | −4 ± 120 | 249 → 255 |

差值都在雜訊內。審查後的修正只影響被 guard 擋下的命令、比對模式與外層的辨識，沒有重新量測。

### `<dynamic>` 的來源

`<dynamic>` 表示整個命令只有一個程式，而且程式名稱以變數開頭，例如 `"$HOME/…"`。

- 主要來源是使用者設定的 Claude Code PreToolUse hook。Claude Code 也用 prefix 執行 hook，所以每次 Bash、Edit 或 Write 之前就多一筆 `rush_ext`。用 `--agent-coverage` 分類這種 hook，結果就是 `<dynamic>`。40 秒的取樣裡，外層增加 20 筆，`<dynamic>` 增加 24 筆，兩者的數量接近。
- 狀態列是另一種形式：一長串指派和 `[ -z … ]`。
- 累計的 209,873 筆 `rush_ext` 裡，`<dynamic>` 占 54%，狀態列占 22%。兩者都不是工具請求，所以沒有請求的時段 M1 接近 100%。它們不列入 `requests`。
- daemon 不記錄是哪一個程式，所以無法從統計分出每個 hook 的比例，也無法排除其他以變數開頭的命令。

## 2026-12-24：外層是 bash 或 sh（[#284](https://github.com/chrischeng-c4/rush/issues/284)）

`SHELL` 是 rush 的 bash shim 時，外層以前用一般規則檢查。外層的 `"$PWD"` 等部分不是固定文字，引號裡的內層又有 rm-guard 自測的 `rm`，所以 guard 認為讀不懂而拒絕，狀態 126。連 `true` 也不能執行。0.8.1 就有這個問題，sh shim 也一樣。

現在 bash 與 sh shim 認得外層，直接交給真正的 shell，由 `rush-agent` 檢查請求。[程式](../../src/agent_outer.rs)從第一個 byte 讀到最後一個，每一段都要是下表的形式，而且讀出的命令要和 `rush-agent` 檢查的相同：

| 部分 | 條件 |
|---|---|
| 還原工作目錄 | 和 Claude Code 2.1.348 或 2.1.358 的文字逐字相同，或沒有這一段 |
| prefix | 絕對路徑，和這個 shim 是同一個執行檔。名稱是 `rush-agent`，或後面有 `--agent-prefix` |
| 內層的固定部分 | bash 版本檢查、關閉選項、移除名稱、rm-guard、`eval`、寫回目錄，都和 Claude Code 的文字相同。選項只限它關閉的那幾個 |
| `eval` 的參數 | 單引號字串，或[沒有引號的單一字](#沒有引號的單一字) |
| snapshot | 有引號或只有一般字元的絕對路徑，在 `shell-snapshots` 裡，名稱以 `snapshot-` 開頭 |
| `export`、`unset -v` | 名稱是大寫，或以 `_proxy` 結尾。不能是會改變 guard 判斷或 shell 讀法的名稱，例如 `HOME`、`CDPATH`、`IFS`、`PS4`、`BASH_ENV`、`RUSH_*`。`LANG`、`LC_*` 只能是空白、`C`、`POSIX` 或 UTF-8（也可以寫成 `utf8`） |
| 變數的值 | 引號字串、一般字元、`$NAME`、`${NAME}`、引號裡的 `"${NAME-…}"` 等。不能有 `[`、反引號或 `$(…)`，即使在引號裡。也不能讓命令間接用到受管制的字詞，例如 `RM_CMD='rm -f'`。`PATH` 裡的資料夾名稱不算，見 [035](035-guard-variables.md) |
| 其他 | 前後沒有別的文字，`-c` 的命令之後沒有別的參數 |

zsh shim 的外層從 [#287](https://github.com/chrischeng-c4/rush/issues/287) 起使用同一個判斷。不符時整段文字先經過 guard，見 [037](037-guard-unknown-forms.md)。

這比 `rush-agent` 的解析嚴格。`rush-agent` 只檢查 `eval` 裡的命令，之後可能把整段文字交給 bash 或 zsh，所以命令前面的部分不能藏其他動作。例如 `export A=1 #` 的註解，或 `export` 之後的換行，會讓兩邊讀到不同的命令。

任何一項不符就照一般規則檢查，和以前相同，有 rm-guard 時就是拒絕。因此下列情況 bash 的請求仍不能執行：

- Claude Code 改變了外層或內層的文字。這時要更新這裡的形式。
- `CLAUDE_ENV_FILE` 有上表以外的內容，例如行尾註解、`$(…)`、小寫的名稱、受管制的字詞，或沒有引號的 `?` 與非 ASCII 文字。

**限制。** 有 bash snapshot 的請求由 bash 執行，刪除工作區外的檔案仍是狀態 126，不會移到垃圾桶。沒有 snapshot 時，含刪除的請求和 zsh 的呼叫相同，內層和 zsh 外層一樣由 rush 執行，檔案移到垃圾桶。見 [019](019-bash-and-sh.md#claude-code-的請求使用-bash-的規則)。

## 沒有引號的單一字

[#343](https://github.com/chrischeng-c4/rush/issues/343)。命令只有一個字、不需要引號時，Claude Code 寫 `eval true`，不是 `eval 'true'`。Claude Code 2.1.358 用 bash 與 zsh 執行 `true`、`pwd`、`ls`、`./run.sh`、`/bin/date` 都是這樣，[樣本](../../tests/fixtures/claude_invocations/prefix-one-word.inv)是錄到的文字。

以前內層和外層都不認得這種形式：

- `SHELL` 是 bash 或 sh shim 時，外層照一般規則檢查。snapshot 有 `function` 寫法又有 `rm` 時（例如裝了 nvm）回傳 126。
- 內層整個交給 zsh，而且沒有經過 guard，所以單字的 `sudo` 會執行。不認得的形式現在也經過 guard，見 [037](037-guard-unknown-forms.md)。

現在只接受 shell 會原樣交給 `eval` 的字：

- 字元限 `A`–`Z`、`a`–`z`、`0`–`9` 和 `_ . / : @ % + , - =`，後面是和引號形式相同的結尾。
- 開頭不能是 `-`（`eval` 的選項）或 `=`（zsh 的程式路徑）。
- `=` 前面沒有 `/` 時是指派（`A=b`），不認得。
- `if`、`time`、`typeset` 等保留字不認得。
- rush 和 zsh 執行結果不同的字不認得：`%` 開頭的工作編號、`..`、`unset`、`run-help`、`which-command`。引號形式仍有這個差異。

其他寫法照原本的規則。認得之後和引號形式走同一條路：`rush-agent` 檢查同一個命令，有 zsh snapshot 時由 rush 執行。
