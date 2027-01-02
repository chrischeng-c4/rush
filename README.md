# rush

`rush` 是用 Rust 寫的 shell，優先支援 Claude Code、Codex 等 coding agent 在同一台主機上並行工作，也讓人能在終端機裡順手地編輯和執行指令。

| 產品優先級 | 使用情境 | 設計取捨 |
|---|---|---|
| **P0 · Agent 執行** | `rush -c`、`rush-agent` / `--agent-prefix`、shell shim | 先確保結果、副作用與安全檢查正確，再降低每條指令的 CPU time，提高併發吞吐量。 |
| **P1 · 人類互動（REPL）** | 在終端機直接使用 `rush` 或 `rush -i` | 以好用為主。提示列要易讀，輸入要流暢，補全和歷史搜尋要容易選擇與取消。 |

**先讓 Rush 自己跑完整條命令，減少回退到 zsh、bash、sh。** Rush 處理引號、變數、glob、管線、重導和結束狀態。優先支援常串在一起的 `find`、`grep`、`xargs`、`jq`。大型 CLI 或維護成本高的操作可以直接啟動原程式。例如 `git rm` 交給 Git 更新 index 和工作區，Rush 不需要為它啟動另一個 shell。

挑選值得內建的形式時，先估**同一期間受影響的呼叫次數 × 每次平均可省的 CPU 時間**，再考量實作、驗證與維護成本。若 40 萬次呼叫各省 1 ms，整台主機就省下 400 CPU 秒。行編輯器、提示列的 Git 分支查詢和 Tab 補全只在 REPL 啟用。

詳見[效能與互動設計原則](docs/performance.md)、[路線圖](docs/roadmap.md)、[管線驗收](docs/issues/021-agent-pipelines.md)與[錯誤訊息實驗](docs/issues/022-agent-diagnostics.md)。

## 基本特性

- 語法：POSIX sh 的常用子集，加上少數幾個常見的 bash 寫法。
- 不支援的語法會明確報錯（結束狀態 2），不會默默做錯。
- 單一執行檔，唯一的相依套件是 `libc`。
- 與 `cap` 無相依關係；`cap` 之後可以把 `rush -c` 當成後端，但這個 repo 不改 `cap`。

量測結果在 [BENCHMARKS.md](BENCHMARKS.md)，包含 rush 比較慢的項目。

## 建置與測試

```bash
CARGO_TARGET_DIR=/tmp/cargo-target/rush-main cargo build --release
```

```bash
CARGO_TARGET_DIR=/tmp/cargo-target/rush-main cargo test
```

執行檔在 `/tmp/cargo-target/rush-main/release/rush`。

## 用法

```text
rush -c '<command>' [name [arg...]]   執行一段指令
rush script.sh [arg...]               執行 script 檔
rush                                  終端機上是互動模式；否則從 stdin 讀指令
rush -i                               強制互動模式
rush -l / -rush                       Login shell（零子行程環境啟動，並讀取 ~/.rush_profile）
選項：-e -u -x -f、-o errexit|nounset|xtrace|noglob|pipefail、-s、-l
```

在 Rusterm（原名 Hangar）裡，互動式 Rush 啟動時會收下它提供的 `RUSTERM_AGENT_BRIEF`，不把這段文字匯出給一般子程序。標準輸入與輸出都連到終端時，直接啟動 `claude`（含 `--name`、`--continue` 和 `--resume`）時以 `--append-system-prompt` 傳入。可用 `RUSTERM_AGENT_CONTEXT=0 claude` 略過。指定自訂提示、帶任務文字、`-p`、管理子命令及不認識的選項都維持原樣。Rusterm 提供的 `RUSTERM_CLAUDE_SETTINGS` 以 `--settings` 傳入，讓 Rusterm 顯示費用和 context 用量；帶任務文字時也會加，已有 `--settings` 時不加（[規則](docs/daemon.md#settings-for-claude)）。新版 Rusterm 的 `rusterm help agent` 提供操作範例。舊的 Hangar 分頁仍然支援：`RUSTERM_SESSION_ID` 和 `RUSTERM_SOCKET` 沒有同時設定時，改用 `HANGAR_*` 這一組（[規則](docs/daemon.md#names-of-the-terminal-app)）。

非互動模式（無 `-l`）不讀任何設定檔。Login shell（`-l` 或 `argv[0]` 以 `-` 開頭）依序執行零子行程環境探索並讀取 `~/.rush_profile`（可選）；互動模式另讀取 `~/.rushrc`（設 `RUSH_NO_RC=1` 可略過兩者）。

`rush --licenses` 印出 rush 的授權（MIT）與第三方授權聲明（`THIRD_PARTY_NOTICES`），包括相依套件、移植的程式碼與 Rust 標準函式庫，結束狀態 0。內容已編進執行檔，不需要其他檔案。哪些內容要列、如何更新，見[第三方授權聲明](docs/third-party-notices.md)。

## 零設定 Login Shell（`rush -l` / `-rush`）

針對從 GUI（如 `Rusterm.app`）直接啟動、缺乏 shell 環境的情況，`src/env_boot.rs` 在不啟動任何外部子行程的前提下完成環境初始化（`< 0.1 ms` `stat` 探索）：

- **`PATH` 探索順序**：
  1. `RUSH_SHIM_DIR`（若設定則永遠固定在索引 `0` 且去重）
  2. `~/.local/bin`、`~/.cargo/bin`（排在 Homebrew 之前，確保 rustup 工具鏈優先）
  3. 開發工具鏈：`~/.local/share/mise/shims`、`~/.bun/bin`、`~/.deno/bin`、`~/go/bin`
  4. Homebrew：`/opt/homebrew/bin`、`/opt/homebrew/sbin`
  5. Google Cloud SDK：`/opt/homebrew/share/google-cloud-sdk/bin`、`~/google-cloud-sdk/bin`
  6. 其餘原本 `PATH` 項目與 `/etc/paths`、按字典序排列的 `/etc/paths.d/*`
- **身分與 Locale 預設**：若缺少 `HOME`/`USER`/`LOGNAME` 則透過 `getpwuid` 補齊；若 `LC_ALL`、`LC_CTYPE`、`LANG` 皆未設定，預設匯出 `LANG=en_US.UTF-8`。
- **設定檔與略過**：`-l` 會讀取可選的 `~/.rush_profile`（互動模式再讀 `~/.rushrc`），結束後再次確保 `RUSH_SHIM_DIR` 位於 `PATH` 最前面；設定 `RUSH_NO_RC=1`（或任何值）可全部略過。非 `-l` 的互動模式若偵測到 `PATH` 缺少 `~/.local/bin` 與 `/opt/homebrew/bin`，也會自動補齊開發環境 `PATH`。

## 為什麼快

1. **減少啟動工作。** 一般 `rush -c` 不讀 shell 設定檔，也不初始化 REPL。Rush 跳過 Rust runtime 的啟動程序，避免連結用不到的動態函式庫。
2. **最後一個指令直接 `exec`**：`rush -c 'git status'` 不會多留一個 shell process 等它。
3. **外部程式用 `posix_spawn`**，不用 `fork`；環境變數沒改過時直接沿用原本的 `environ`；`PATH` 查找結果有快取。
4. **在程序內執行常見形式。** `find`、`grep`、`xargs`、`jq` 等工具只內建已驗證的子集。直接執行外部程式也能避免整條命令退回 shell。
5. **`$(...)` 的快速路徑**：`$(< file)`、純 builtin、內建工具都不 fork；單一外部程式直接 spawn，不多 fork 一層 subshell。
6. **依管線選擇執行方式。** 可安全合併的形式在同一程序執行。其他管線保留分段、重導和等候子程序的語意。

### 內建工具的安全規則

參數超出支援範圍時，Rush 優先直接執行原工具。若讀到資料後才能判斷，必須保留已讀內容，避免重複輸出或再做一次有副作用的操作。

- 通常只有 `PATH` 指向 `/bin/<name>` 或 `/usr/bin/<name>` 時才使用內建工具。`jq` 也接受 `/opt/homebrew/bin/jq` 和 `/usr/local/bin/jq`。使用者的同名包裝程式仍由 `PATH` 決定。
- 設 `RUSH_EXTERNAL=1` 可完全關閉內建工具。
- REPL 把 `grep`、`ls` 等外部工具放在獨立程序執行，保留 Ctrl-C 中斷與 Ctrl-Z 暫停。像 `cd` 這類改變 shell 狀態的 builtin 仍在 shell 內執行。
- 內建工具讀的是 process 的 locale。script 裡改過 `LC_ALL`、`LC_CTYPE`、`LC_COLLATE`、`LC_NUMERIC`、`LC_TIME`、`LANG`、`TZ` 等變數，或指令前面有暫時的變數指定（`LC_ALL=C sort f`）時，一律執行外部程式。
- `env`、`printenv`、`which`、`uname` 讀的是 process 的環境。shell 的環境與啟動時不完全相同（`export`、`unset`、改過 `PATH`、`cd` 之後的 `PWD`，或啟動時 `PWD` 不是目前目錄）時，一律執行外部程式。Agent prefix 模式會套用 snapshot 的 `PATH`，所以這四個在那條路徑上是外部程式。
- `RUSH_TOOL_STRICT=1` 供測試工具的內建範圍。工具不接手時通常回傳 125。這個設定不能證明整條命令沒有啟動外部工具，例如 `xargs` 仍可能直接啟動它的子命令。
- 測試 `tests/tools.rs`（190 個案例，另有 30 個形式確認在 process 內或不在 process 內）與 `tests/text_tools.rs`（C locale 182 個、`en_US.UTF-8` 69 個）逐一比對內建工具與系統程式的 stdout、stderr、結束狀態，含錯誤情況；後者另外確認其中 209 個形式確實在 process 內執行。

| 工具 | 內建版本接受的形式 | 其餘情況 |
|---|---|---|
| `cat` | 無選項或 `-n`；檔案或 stdin | 交給 `/bin/cat` |
| `wc` | `-l -c -w` 的組合。有 `-w` 且 locale 不是 C 時：只處理檔案，而且內容必須全是 ASCII | 無選項、`-m`、非 C locale 的 stdin 等交給 `/usr/bin/wc` |
| `head` | `-n N`、`-nN`、`-N`；stdin 或任意個檔案 | `-c` 等交給外部程式 |
| `tail` | `-n N`、`-N`、`-n +N`；stdin 或任意個檔案，每個檔案不超過 8 MiB | `-f`、`-c` 等交給外部程式 |
| `grep` | 選項為 `-i -v -c -n -q -F -E -l -o -h -H -r -R`、`-e 樣式`（可多個）、`-A/-B/-C N` 的組合；BRE 與 ERE（見下方 regex 的範圍）；stdin、多個檔案、`-r` 加目錄 | `-w -x -m -L -f`、長選項、`\{n\}`（BRE）、back reference、binary 檔、沒有 `-r` 的目錄、`-r` 遇到 symlink 或特殊檔、UTF-8 locale 下內容不是合法 UTF-8 的檔案、設了 `GREP_OPTIONS`、總大小超過 64 MiB：交給 `/usr/bin/grep`。stdin 含無效的 UTF-8 時仍在 process 內，結果相同，見 [031](docs/issues/031-grep-invalid-bytes.md) |
| `sed` | 選項 `-n -E -e`；位址 `N`、`N,M`、`N,$`、`$`、`/regex/`；指令 `p d q`、`s/re/替換/[g][p]`（替換字串可用 `&`、`\&`、`\\`），以 `;` 或多個 `-e` 連接 | `-i -f`、`{}`、`!`、`0` 位址、`\1`、替換字串裡的 `\n`、數字旗標、可匹配空字串的 `s` 樣式、其他指令：交給 `/usr/bin/sed` |
| `ls` | 輸出不是終端機；選項為 `-1 -a -A -l` 的組合；最多一個目錄 | 檔案運算元加 `-l`、其他選項、裝置檔、設了 `BLOCKSIZE`、`LC_TIME` 不是 C 或 `en_*`、終端機輸出：交給 `/bin/ls` |
| `find` | 需有起點。支援 `-name`、`-iname`、`-type f/d/l`、`-maxdepth N`、`-mindepth N` 和結尾的 `-print` 或 `-print0` | 其他形式可執行原生 find。agent 的 `-delete` 受 guard 限制。Claude 函式另見下文 |
| `xargs` | `xargs echo`、`xargs wc -l`、小批次 `xargs -0 jq -r .name` | `-P`、`-n`、`-I` 等直接執行原程式。見 [005](docs/issues/005-xargs-and-awk-subset.md) |
| `jq` | 欄位、陣列、`select`、`map` 和 `-r`、`-c`、`-e` 等常用選項 | `--arg`、`--slurp`、`reduce` 等直接執行原程式。見 [006](docs/issues/006-jq-subset.md) |
| `sort` | 選項 `-r -n -u` 的組合；stdin 或一般檔案。UTF-8 locale 用 `strcoll` 排序 | `-k -t -f` 等、檔案不存在或不是一般檔、`-n` 在非 C locale 遇到 `,` 或讀 stdin：交給 `/usr/bin/sort` |
| `uniq` | 選項 `-c -d -u`；stdin 或一個檔案 | `-i -f -s`、輸出檔運算元：交給外部程式 |
| `cut` | `-d X -f LIST [-s]`、`-c LIST`、`-b LIST`；stdin 或檔案 | 多位元組分隔字元、`--` 長選項、UTF-8 locale 下 `-c` 遇到不合法 UTF-8 的檔案：交給外部程式 |
| `tr` | `tr SET1 SET2`、`tr -d SET`、`tr -s SET`；集合為 ASCII 字元、範圍 `a-z`、`\n \t \r \\`、`[:class:]` | `-c`、`-ds`、`[a*n]`、`[=x=]`、非 ASCII 的集合、UTF-8 locale 下的 class：交給 `/usr/bin/tr` |
| `basename` `dirname` `mkdir [-p]` `touch` | 無其他選項 | 交給外部程式 |
| `seq` | `seq LAST`、`seq FIRST LAST`、`seq FIRST STEP LAST`；整數，每個最多 6 位數 | 小數、7 位數以上（系統程式會印成 `1e+06`）、`-w -s -f`、step 為 0 或方向不對（系統程式報錯）：交給 `/usr/bin/seq` |
| `id` | 無參數，或 `-u -un -g -gn -G -Gn` 其中一個 | 指定使用者、其他選項、real 與 effective 身分不同：交給 `/usr/bin/id` |
| `whoami` `hostname` | 無參數 | 交給外部程式 |
| `uname` | 無參數，或 `-s -n -r -v -m -p -a` 其中一個 | 合併的選項（`-sr`）、環境裡有 `UNAME_*`：交給 `/usr/bin/uname` |
| `env` | 無參數（印出環境） | 任何參數、環境裡有 `DYLD_*`（macOS 啟動系統程式時會移除它們）：交給 `/usr/bin/env` |
| `printenv` | 無參數，或一個 `NAME` | 多個名稱、選項、`DYLD_*`：交給 `/usr/bin/printenv` |
| `which` | `which NAME...`、`which -a NAME...`；名稱不含 `/` | `-s`、含 `/` 的名稱、`PATH` 有空的項目：交給 `/usr/bin/which` |

內建的 regex 引擎（`src/regex.rs`）支援：一般字元、`.`、`[...]`（範圍、`[:class:]`、否定）、`^`、`$`、`*`，ERE 另有 `+ ? {n,m} |` 與群組；匹配採 POSIX 的 leftmost-longest，搜尋時間與行長成線性（沒有行長上限）。樣式含有其他語法（back reference、`\w`、`\b`、BRE 的 `\(\)` 與 `\{\}`、非 ASCII 字元）時，工具會交給外部程式。沒有採用 `regex` crate，量測見 `BENCHMARKS.md` 的「Agent path」一節。

## Google CLI 與 Kubernetes

非互動的 `rush -c`、agent prefix 和 zsh shim 可以直接執行部分 `gcloud`、`gsutil`、`gws`、`kubectl` 和 `kustomize` 查詢。照常使用原指令，例如

```sh
rush -c 'echo "$(gcloud config get-value project)"'
rush -c 'gcloud run services list --format=json'
rush -c 'gcloud projects list --filter=labels.env=dev --sort-by=name,projectId --format=json'
rush -c 'gsutil ls "gs://example-bucket/logs/**/*.txt"'
rush -c 'gws schema drive.files.list'
rush -c 'gws sheets +read --spreadsheet ID --range A1:B5'
rush -c 'kubectl config current-context'
rush -c 'kubectl top pods --sort-by=memory'
rush -c 'kubectl api-resources --api-group=apps -o name'
rush -c 'kustomize build overlays/dev'
rush -c 'kubectl get pods -n default -o json | jq ".items[].metadata.name"'
```

本機設定、`gws` 的 help 與 `schema`、`gsutil hash -m` 和受支援的 YAML 渲染由 Rust 在行程內完成。網路讀取使用 macOS 的 `rush --daemon`。Google Cloud 沿用 SDK 登入，Workspace 的原生路徑使用 `GOOGLE_WORKSPACE_CLI_TOKEN`，macOS 上也能沿用 `gws` 的登入與服務帳戶憑證，Kubernetes 從 kubeconfig 取得叢集和身分。缺少 daemon、自訂代理或使用不支援的登入方式或參數時會交回原 CLI。Linux 目前提供本機操作，網路命令交回原版。寫入和部署仍會執行原程式，請依原有的授權和安全流程操作。原版 `gws` 遇到解不開的憑證時可能把它刪掉。

`kustomize build` 與 `kubectl kustomize` 使用相同的本機渲染器，涵蓋常見 overlay、patch、多行設定、ConfigMap 與 Secret 產生器。詳細限制和輸入範例見 [022g](docs/issues/022g-kustomize.md)。

每次 daemon 回覆上限是 16 MiB。`gsutil cat` 以 1 MiB 分段驗證並輸出，`gws --page-all` 逐頁讀取。中斷後已輸出的片段會保留，Rush 不會自動從頭重跑。遇到限流時 Rush 直接回報，不會等待 Cloud SDK 的自動重試。詳細差異見 [022k](docs/issues/022k-verification.md#429-限流)。設定 `RUSH_EXTERNAL=1` 可要求執行原版 CLI。

[支援矩陣與回退限制](docs/issues/022-google-cli.md) · [原版差分測試](scripts/google-cli-parity.py) · [效能量測](BENCHMARKS.md#google-cli-022)

## Agent prefix mode

Claude Code 的每個 Bash tool call 會以 `zsh -c '<invocation>'` 執行；設了 `CLAUDE_CODE_SHELL_PREFIX=<prefix>` 之後改成 `<prefix> '<invocation>'`，hook 指令與 status line 也走同一條路。rush 可以當這個 prefix：

```sh
ln -s /path/to/rush /some/dir/rush-agent      # 程式名稱是 rush-agent 時進入 prefix 模式
CLAUDE_CODE_SHELL_PREFIX=/some/dir/rush-agent claude
```

也可以寫成 `rush --agent-prefix '<invocation>'`。這只影響設了這個環境變數的那一個 session；rush 不會修改任何設定檔。

**每次呼叫 `rush-agent` 或 `rush --agent-prefix` 都會啟動新的程序。** 同一筆呼叫內可以共用 shell 和合併管線。若另經 login shell 或巢狀 shim，一筆請求可能啟動多個程序。Rusterm 的 `rustermd` 保存終端 session，[Rush daemon](docs/daemon.md) 收集遙測、管理重型命令的併發，並處理部分 CLI 的網路操作。一般 shell 命令仍在呼叫端執行。

### 搜尋與 JSON 管線

以下案例用 zsh 方言的 agent prefix 或 zsh shim 驗證。

```sh
grep -l TODO src/**/*.rs | sort
jq -r '.items[] | select(.active) | .name' config.json | grep '^a' | head -n 2
find data -type f -name '*.json' -print0 | xargs -0 jq -r '.name' | grep '^a' | sort
```

`src/**/*.rs` 由 shell 展開。引號內的 `'*.json'` 由 find 解讀。用 NUL 分隔檔名，含空格、引號或換行的路徑都能完整傳給 jq。只列出路徑時也要考慮輸出的分隔符，例如 `grep -l` 輸出的換行不能保證保留檔名邊界。

`route=rush` 表示 Rush 控制這次呼叫，單一工具仍可能是 `status=external`。`--agent-coverage` 只做靜態判斷。實際啟動情況還要檢查外層 login shell、各段工具和執行中的 `grep` 回退。

### 路由

| 情況 | 由誰執行 | trace 的 route |
|---|---|---|
| Rush 能正確處理 Bash tool call 的 shell 語意 | Rush 控制整條命令，各段可用內建工具或直接執行外部程式 | `rush` |
| invocation 的形式 Rush 不認得 | 原樣交給目標 shell | `zsh` 或 `bash` |
| 指令有 Rush 尚未支援的語法、snapshot 定義或執行語意 | guard 允許時交給相符的 shell | `zsh` 或 `bash` |
| 直接指令（例如 hook、status line），rush 能以 sh 語意執行 | rush 自己執行 | `rush` |
| 直接指令需要回退到 sh | 交給 `/bin/sh -c` | `sh` |
| guard 不允許 | 拒絕執行並說明原因，狀態 126 | `blocked` |

`RUSH_AGENT_TRACE=<檔案>` 會記錄路由及原因。一次工具請求可以包括外層 login shell、prefix 與 shim，因此一筆 trace 不等於一次獨立請求。見 [020 的調查與驗證](docs/issues/020-claude-prefix-fallbacks.md)。

**只加上無害旗標的 alias。** snapshot 裡的 alias 通常讓指令走 zsh。例外是 alias 的值為「同一個指令加上對這次呼叫沒有作用的旗標」，這時 rush 不經 alias 直接執行，結果與 zsh 相同：

| alias | 認得的值 | 這次呼叫必須符合 |
|---|---|---|
| `ls` | `ls -G` | 環境沒有 `CLICOLOR_FORCE` |
| `grep` | `grep` 加上 `--color=auto` 與 `--exclude-dir=...` | 每個參數都是 literal；沒有長選項；沒有含 `r`、`R`、`d` 的旗標（`--exclude-dir` 只在搜尋目錄時有作用）；環境沒有 `GREP_OPTIONS` |

共同條件：stdout 與 stderr 都不是終端機；指令文字裡沒有 `/dev/tty`、`/dev/std*`、`/dev/fd`、`COLOR`；snapshot 裡這個名稱沒有第二個定義（function 或另一個 alias）。任何一項不符合就照舊交給 zsh。其他 alias（`ll='ls -lh'`、`egrep='grep -E'` 等）一律走 zsh。

在這台機器上，`ls` 適用這條規則；`grep` 不適用，因為 snapshot 另外有 Claude Code 產生的 `function grep`。它有自己的規則，見下一段。

**Claude Code 的 `function grep`。** Claude Code 會在 snapshot 裡寫一個 `function grep`：大多數情況下執行它內建的 ugrep（`ARGV0=ugrep <claude 執行檔> -G --ignore-files --hidden -I --encoding=UTF-8 --exclude-dir=.git …`），少數情況執行 `command grep`。ugrep 與系統的 `grep` 結果不完全相同，所以 rush 只接手它能得到相同結果的形式：**搜尋單一個一般文字檔**、**讀 stdin 的搜尋**（見「讀 stdin 的 `grep`」），以及**多檔與遞迴搜尋**（見「多個檔案與資料夾的 `grep`」）。其他照舊交給 zsh。搜尋單一檔案的全部條件：

| 項目 | 必須符合 |
|---|---|
| snapshot | `grep` 的定義只有這個 function，最多再加上一個上表的 alias；function 的內容是 rush 認得的那一版（比對雜湊，見下）；function 裡用 `-x` 測試的兩個 `claude` 執行檔至少有一個可執行 |
| 位置 | 任何位置都可以（`cd x && grep …`、pipeline、`if`、迴圈）；前面沒有變數指定（`LC_ALL=C grep …`）。檔案在**執行到這個 `grep` 時**才檢查 |
| 參數 | 旗標與樣式是 literal，檔名可以來自變數或 glob；`grep [旗標] 樣式 檔案`，旗標在樣式之前；沒有 `--` |
| 旗標 | 只有 `-n -i -c -l -o -w -x -q -v -h -H -s -E -F`、`-A/-B/-C 數字`、`-m 數字`（不是 0）、一個 `-e 樣式`。不接手的組合：`-c` 與 `-l` 或 `-o`；`-h` 與 `-H`；`-o` 與 `-w`、`-x` 或 `-A/-B/-C`；`-m` 與 `-A/-B/-C` |
| 檔案 | 剛好一個（沒有同時用 `-v` 和 `-c`）；存在；是一般檔案（不是目錄、不是 symlink）；16 MB 以內；內容是合法的 UTF-8，沒有 BOM，除了 tab 與換行沒有其他控制字元（所以 binary 檔、CRLF 檔不走這條路，改由下一節的規則判斷）；檔名沒有 `$`、`^`、換行；這個檔案不是 `grep` 的 stdout 或 stderr |
| 樣式 | 只有 ASCII；不以 `-` 開頭；不能匹配空字串（ugrep 不把空的匹配算作匹配，所以 `z*`、`.*`、空樣式都不接手）；沒有 `-E`、`-F` 時樣式不是剛好 `.+`（ugrep 對它另有行為）；`-w` 時樣式沒有 `* + ? | {`（單一檔案改由下一段的搜尋處理，stdin 交給 zsh）；只用這些寫法：一般字元、`.`、`[a-z0-9_]` 這類簡單的集合、`*`、`+`、`?`、`( )`、`|`、開頭的 `^`、結尾的 `$`、`\.`、`\*`、`\+`、`\|`。`-F` 時只有一般字元與 `.` |
| 檔案有非 ASCII 字元時 | 樣式只能是一般字元與 `\.`；不能有 `-i`、`-w`、`-x`（兩個程式對「一個字元」「單字邊界」「大小寫」的看法可能不同） |
| 目前目錄 | 不是 home、`~/Library`、home 的上一層、`/`（function 在這些目錄會多加旗標） |
| 其他 | 上一段的共同條件（輸出不是終端機等）；環境沒有 `GREP_OPTIONS` |

**多個檔案與資料夾的 `grep`。** rush 自己搜尋，包含兩個以上檔案有匹配、`-c`、`-v`、`-r`、`-R`。

**檔案順序：刻意與 zsh 不同。** ugrep 用多個執行緒搜尋，zsh 裡同一個指令每次執行，檔案在輸出裡的順序都可能不同（實測：10 個檔案的 `grep -n` 跑 30 次有 30 種輸出）。rush 用固定順序，每次執行、每個 locale 都相同：

1. 指令上的檔案，依參數順序。
2. 資料夾裡，深度優先；每個資料夾的名稱依 byte 排序（`B`、`_x`、`a/…`、`a.c`、`b`、中文）。
3. 找不到的參數與讀不到的資料夾，警告寫在所有輸出之前；讀不到的檔案，警告寫在輪到它的時候。

與 zsh 相同的部分：輸出的行的集合、同一個檔案內的行順序、context 的分隔線 `--`（只在同一個檔案內，兩個檔案之間沒有）、stderr 的訊息、結束狀態。`| head -N` 得到的是上述固定順序的前 N 行，是 zsh 可能得到的結果之一。

支援的旗標：`-n -i -c -l -L -o -w -x -q -v -h -H -s -E -F -r -R -A -B -C -m -e`，以及 `--include=GLOB`、`--exclude=GLOB`、`--exclude-dir=GLOB`（GLOB 只能有英數字、`.`、`_`、`-`、`*`）。樣式的條件同單一檔案。不接手：`-L` 搭配 `-l`、`-o`、`-q`、`-c`；`-c` 搭配 `-l` 或 `-o`；`-h` 搭配 `-H`；`-o` 搭配 `-w`、`-x` 或 context；`-m` 搭配 context；沒有 `-r` 時 `-v` 搭配 `-l` 或 `-q`（function 這時執行系統的 `grep`）。

**`-v` 照 ugrep 的行為**（和系統的 `grep` 不同）：`-l`、`-q` 選的是**沒有任何一行匹配**的檔案（含空檔案），`-L` 選有匹配的檔案；`-c` 在檔案沒有結尾換行時少算 1（最小 0），而且 `-m` 沒有作用。`-m0` 代表不限制。單一檔案的 `-vc` 也走這條路。

**輸出到 `/dev/null`** 時 ugrep 的行為和 `-q` 相同（`-v`、`-L` 的狀態因此不同），但仍印路徑的警告；rush 照做。不顯示內容的搜尋（`-q` 或輸出到 `/dev/null`）在找到符合之後，仍計入後面讀不到的檔案（狀態 2）；例外是沒有 `-r` 的 `-l`、`-L`，停在第一個被選中的檔案。走訪資料夾時，ugrep 在符合之後印哪些警告每次可能不同（多執行緒）；rush 一律全部計入。沒有 `-r` 而有 `-v` 時，function 改用系統的 `grep`，rush 交給 zsh。`-v` 搭配 `-l`、`-q`、`-L` 而沒有 `-r` 也一樣。

**讀檔的規則**（依實測的 ugrep 行為）：

- 前 256 KB 有 NUL 的檔案是 binary，`-I` 讓它完全沒有輸出（`-c` 也沒有那一行）。NUL 在更後面的檔案照常搜尋。
- UTF-8 的 BOM 不輸出。
- `\r\n` 結尾的行：`$` 與 `-x` 也會匹配到 `\r` 之前；輸出保留 `\r`。
- 讀不到的檔案或資料夾：印出 `ugrep: warning: …`，狀態 2（`-s`、`-q` 不印）。資料夾裡的 FIFO、socket 略過。`-r` 不跟隨走訪到的 symlink。
- 標準輸出那個檔案不搜尋（`grep -r foo . > out`）。
- 沒有 `-r` 的目錄參數只搜裡面第一層的檔案；`-l`、`-L` 時不搜，印出 `ugrep: X is a directory`。`/dev/null` 當空檔案。
- UTF-16、UTF-32（有 BOM）先解碼再搜尋。
- 遞迴搜尋而沒有路徑參數時，ugrep 也搜尋空的 stdin，所以 `-c` 會多一行 `(standard input):0`。rush 照做。
- `.git .svn .hg .bzr .jj .sl` 資料夾不搜尋。

**少數內容 rush 不自己讀**：超過 64 MB；不是文字的 UTF-16、UTF-32；`-i` 而內容有會匹配 ASCII 字母的字元（`ſ`、Kelvin 符號、兩種 `i`）；樣式不是一般字元而可能匹配的行不是 UTF-8；`-w` 而匹配的旁邊是非 ASCII 字元，或匹配的頭尾不是單字字元；`-o` 加 `$` 而行尾是 `\r`。遇到時如果 rush 還沒有輸出任何東西，**整個搜尋交給 zsh**（啟動一次 zsh，trace 是 `grep<TAB>zsh: <原因>`）；如果已經開始輸出（超過 32 KB，或已寫出警告），只把**這一個檔案**交給 function，輸出放在該檔案的位置（trace 是 `grep<TAB>part: <原因>`）。後者每個這種檔案啟動一次 zsh。

**`.gitignore`**（`--ignore-files`）由 rush 實作（`src/agent_ignore.rs`）。這些是實測的 ugrep 行為，和 git 不完全相同：

| 寫法 | 比對的對象 |
|---|---|
| 沒有 `/`（結尾除外），例如 `*.log`、`build/` | 名稱；這個資料夾和以下各層。結尾 `/` 只匹配資料夾 |
| `/` 開頭，例如 `/a.txt` | 相對於該 `.gitignore` 所在資料夾的路徑 |
| 中間有 `/`，含 `**/` 開頭，例如 `src/*.o`、`**/gen` | **ugrep 印出的整個路徑**（去掉開頭的 `./`）。所以 `grep -r x .` 與 `grep -r x sub` 的結果可能不同，rush 照做 |
| `!` 開頭 | 最後一行匹配的決定；下層資料夾的行在上層之後。`!` 加回來的名稱連 `--exclude`、`--exclude-dir` 與 function 排除的 `.git` 等都蓋過，不蓋過 `--include` |

只讀走訪到的資料夾裡的 `.gitignore`；指令上直接列出的檔案永遠會搜尋。支援 `*`、`?`、`[...]`、`**`（整段）。**rush 不讀的寫法，整個搜尋交給 zsh**：`\`（開頭的 `\#`、`\!` 除外）、`{ }`、不是整段的 `**`（`a**`、`**.log`）、`.` 或 `..` 段、`[[...]]`、沒有結束的 `[`；`.gitignore` 是 symlink、超過 1 MB 或不是 UTF-8 時也是。

**何時決定。** rush 先列完指令上所有資料夾（檔名與 `.gitignore`，不讀被搜尋的檔案），才輸出第一個 byte。所以資料夾裡遇到的任何理由，不論在樹的哪個位置，都在輸出之前把整個搜尋交給 zsh；輸出開始之後不會整個重跑（[#44](https://github.com/chrischeng-c4/rush/issues/44)）。之後只有上面的單一檔案情況。輸出開始之後 rush 內部發生 panic 時，印 `rush: grep: internal error, the result is incomplete`，狀態 2，不重跑。

**整個搜尋交給 zsh 的其他情況**（在輸出任何東西之前決定）：上面的 `.gitignore` 寫法；`.gitignore` 是 symlink、讀不到、不是 UTF-8 或達 1 MB；資料夾因權限以外的原因讀不到；資料夾深度超過 100 層（ugrep 到此停止並警告）；`-R` 遇到 symlink（要照做 ugrep 跟隨 symlink 與偵測迴圈的行為，還沒有比對）；指令上的參數是 FIFO、其他裝置（`/dev/null` 除外）；參數路徑含 `//` 或換行，或是空字串；版本控制資料夾當參數；home 與其上層目錄（function 在這些地方多給 ugrep 參數）；沒有給檔案而 stdin 不是 `/dev/null`；檔名不是 UTF-8 或含換行；檔名以 `-` 開頭或含 `$`、`^`，而且該檔案需要交給 function；輸出已關閉；`GREP_OPTIONS`；`C` 與 UTF-8 以外的 locale；snapshot 裡 `grep` 的 alias 還有效，而且是 `-r`、`-R`（alias 排除資料夾；Claude Code 產生的 snapshot 會 `unalias grep`）。

**何時交給 zsh。** 判斷在執行到這個 `grep` 時進行，不符合就只有這個 `grep` 交給 zsh（trace 多一行 `grep<TAB>zsh: <原因>`）。迴圈或函式裡的 `grep`，除非是單一、現在就存在的文字檔，整條指令仍交給 zsh：萬一每一圈都退回，啟動很多次 zsh 比整條交給 zsh 更貴。

**量測**在 [BENCHMARKS.md](BENCHMARKS.md) 的「多檔與遞迴的 `grep`」。檔案多時 CPU 時間約是 zsh 的一半；rush 只用一個執行緒，經過時間可能比 ugrep 長。比 zsh 慢的情況：rush 執行到一半才發現要交給 zsh 時，已經讀過的部分是多出來的成本；很大的樹接 `| head` 時，rush 會先列出全部檔案才開始搜尋（量測見 [BENCHMARKS.md](BENCHMARKS.md)）。

**已知差異：**

- 檔案順序固定（上面的說明）。
- `.gitignore` 與讀檔規則是依這個版本的 ugrep 實測的；升級 Claude Code 後要重跑 `cargo test --test agent_grep`。
- 大樹上 rush 只用一個執行緒，ugrep 用多個：CPU 時間比 zsh 少，但經過時間可能比 zsh 長。
- 很大的樹接 `| head`：rush 先走訪完整棵樹才輸出第一行，檔案越多（數萬個）CPU 時間越可能比 zsh 多。
- 輸出開始之後才把單一檔案交給 function，而 function 執行失敗時，rush 在 stderr 印 `rush: grep: <檔名>: not searched …, the result is incomplete`，狀態 2（`-s`、`-q` 也印）。
- 交給 zsh 之前讀過的檔案是白讀的，這種情況會比整條交給 zsh 多花那段時間。
- 在 rush 讀檔與 ugrep 讀檔之間（交給 zsh 時）檔案若被別的程式改掉，看到的是新內容。
- 寫入失敗（讀取端已關閉）時，`grep` 回傳 1，和 ugrep 相同；rush 每 32 KB 寫出一次，pipe 中斷的時間點可能不同。
- 未加引號的 glob 沒有符合時，訊息、行號與停止的範圍和 zsh 相同（見「和 zsh 的結果」）。

**讀 stdin 的 `grep`。** 沒有檔案參數、從 stdin 讀的形式（`… | grep 樣式`、`grep 樣式 < 檔案`）也由 rush 接手，不限於指令的第一個簡單指令：`cd x && … | grep`、pipeline 中段、`&&` 串接都可以。執行前只能檢查參數，所以分兩步：

1. 路由時：旗標與樣式符合上表（旗標的組合條件同上），不接手 `-c` 與 `-q` 同時出現，`grep` 前面沒有變數指定。以下情況整條指令交給 zsh，因為讀 stdin 的量或結束狀態會和 zsh 不同，不能等到執行時才退回：
   - `grep` 有 `-q`、`-m` 或 `-l`（會提早結束），而且它的 stdin 可能和後面的指令共用：它沒有自己的 `<`、`<<`、`<<<`，也不是 pipeline 中接在 `|` 後面的那一段。例如 `(grep -q x; wc -l) < f`、`cat f | { grep -m1 x; cat; }`、`while grep -q x; do …; done < f`。`cat f | grep -q x` 與 `grep -q x < f` 仍由 rush 執行。
   - 指令可能開啟 `pipefail`（`set -o pipefail`、`set -eo pipefail`、`set` 或 `command` 的參數不是 literal 而無法判斷，或 `trap` 的內容提到 pipefail 或不是 literal），又有讀 stdin 的 `grep`。
   - `trap` 的內容裡有 `grep`（rush 不檢查 `trap` 裡的指令）。
   - snapshot 裡（不在 function 內）有 `setopt pipefail` 這類敘述：這時 rush 完全不接手 `grep`。
2. 執行到這個 `grep` 時，rush 先把 stdin 讀進來，再判斷。以下條件都符合才由 rush 搜尋：
   - 內容是合法的 UTF-8，沒有 BOM（ugrep 會去掉 BOM），除了 tab 與換行沒有其他控制字元（binary、CRLF 不接手）；非空的內容結尾必須是換行。
   - 內容有非 ASCII 字元時，樣式只能是一般字元與 `\.`，而且沒有 `-i`、`-w`、`-x`。
   - 大小上限 **16 MB**。stdin 是一般檔案（`< 檔案`）時整份讀入；是 pipe 或其他 fd 時，**100 ms 內**必須讀到結尾，否則不接手。
   - stdin 不是終端機，也沒有關閉。

不符合時，只有這一個 `grep` 交給 zsh：rush 啟動 `zsh`，載入同一份 snapshot，執行原本的 function，並把已讀的內容加上剩下的 stdin 依序接給它。所以不會結束的輸入（`tail -f 檔案 | grep 樣式`）照樣邊讀邊印，只是最前面的輸出最多晚 100 ms。這時 trace（`RUSH_AGENT_TRACE`）會多一行 `grep<TAB>zsh: <原因>`。如果 rush 沒辦法把已讀的輸入交給 zsh（建立 pipe 或 process 失敗），`grep` 印出錯誤並回傳狀態 2，不會搜尋缺了一部分的輸入。

**已知差異：提早停止時讀取的量。** rush 讀多少輸入、上游會不會收到 SIGPIPE，和 zsh 裡的 ugrep 不一定相同。要看得到差異，通常需要三件事同時成立：輸入很大、`grep` 或它的上游提早停止、後面還有指令讀同一個 stdin（`tee` 那種則是上游另外有輸出）。以下是在 30000 行的 `big.txt` 上量到的例子，確切數字會隨 pipe 的時間點變動：

- `(grep foo | head -1; wc -l) < big.txt`：`wc` 在 zsh 是 0，rush 約 25000。ugrep 會讀完整個檔案；rush 的 `grep` 在 `head` 關閉 pipe 時就停了。這個 `grep` 沒有 `-q`、`-m`、`-l`，所以上面的路由規則不適用。
- `cat big.txt | (cat | grep -q foo; wc -l)`，以及 `(cat | grep -q foo; wc -l) < big.txt`：`wc` 在 zsh 是約 18500，rush 是 0。rush 先讀完輸入，上游的 `cat` 收不到 SIGPIPE。
- `cat big.txt | tee t | grep -q foo; wc -l < t`：`t` 在 zsh 只有約 11000 行，rush 是完整的 30000 行。原因和上一項相同。

**MULTIOS。** 同一個 fd 有兩個 redirection，或 redirection 加上 pipe（例如 `cmd > f | cat`、`cmd | wc < f`、`cmd > a > b`），zsh 會把輸出同時送到兩邊（`MULTIOS`）。rush 不自己實作這個行為，所以這類指令整條交給 zsh。

**提早結束的讀取。** `head`、`sed q` 這類提早結束的指令讀過的 stdin 檔案，位置會還回去，後面的指令可以接著讀（例如 `(head -1; grep -c foo) < 檔案`）。

較慢的上游（例如 `cargo build 2>&1 | grep error`）通常超過 100 ms，會走退回 zsh 的路，速度與原本相近。

這條規則綁在 Claude Code 產生的 function 上：

- [`KNOWN_GREP_VERSIONS`](src/agent.rs) 保存已驗證的 Claude `grep` 定義。比對時會排除 home 目錄和執行檔路徑。未知定義交給 zsh。
- 兩個執行檔都不能執行時（例如 Claude Code 更新後舊路徑消失），function 改執行 `command grep`。rush 在指令裡第一個 `grep` 時檢查這兩個路徑（不快取），不成立就把整條指令交給 zsh。沒有 `grep` 的指令不檢查。
- 檢查目前的 snapshot：`rush --agent-grep-hash ~/.claude/shell-snapshots/<最新的 snapshot>`，會印出雜湊與 `known`、`function not known: strict candidate`，或 `function not known: diagnostic only; not eligible for KNOWN_GREP_VERSIONS`。
- 若顯示 `strict candidate`，表示通過嚴格核對但尚未登錄：
  1. 將去除個人路徑的函式存成 `tests/fixtures/claude_grep_function_v<version>.txt`。
  2. 新增實際載入該候選 fixture 的版本專屬比對測試（例如 `tests/snapshot_<version>.rs`，可參考 `tests/snapshot_2_1_358.rs`），確認 `C` 與 `en_US.UTF-8` 兩種 locale 下與原函式在 `/bin/zsh` 的 stdout、stderr、狀態與回退一致，並用 `RUSH_AGENT_TRACE` 斷言支援的形式確實走 `rush`（避免全退回 `zsh` 誤判通過），以及改動過的候選 fixture 會退回 `zsh` 並記錄 `function not known`。
  3. 將版本、嚴格雜湊、fixture 路徑與 `opt_guard` 加入 `src/agent.rs` 的 `KNOWN_GREP_VERSIONS`，執行 `cargo test --locked --test snapshot_<version> -- --nocapture`（並確認候選 fixture 錯誤時測試真的會失敗）。
  4. 另可執行 `cargo test --locked --test agent_prefix grep_function_of_claude_code` 作為 **ugrep 回歸測試**（該測試固定讀取舊版 2.1.346 的 `tests/fixtures/claude_grep_function.txt`，**不會**測到新加入的候選 fixture）。
- 若顯示 `diagnostic only`，表示函式重複定義或結構未通過嚴格核對（例如路徑與執行檔不符、多出選項）；該雜湊僅供診斷，**不可**直接填入 `KNOWN_GREP_VERSIONS`，須先確認重複定義或更新 `grep_function_hash` 核對規則，再重新取得嚴格候選值。
- 即使雜湊沒變，`claude` 執行檔裡的 ugrep 也可能隨版本改變行為；升級 Claude Code 後重跑同一個測試即可確認。
- Claude 的 `find` 對已驗證的兩種函式和唯讀參數，直接啟動該函式會選的 `bfs`，保留深度優先順序、排除目錄與狀態轉換。兩個 helper 都不可執行時依 `PATH` 選用原生 find。其他定義仍交給 zsh。詳見 [021](docs/issues/021-agent-pipelines.md)。

Rush 支援 Claude 透過 `shopt` 或 `setopt` 設定選項的常見包裝，範例見 [Claude 呼叫測試資料](tests/fixtures/claude_invocations/)。遇到未知形式時，trace 會記下 `the form of the invocation is not known`。

若快照啟用 `nocaseglob` 或 `numericglobsort`，Rush 可處理 `grep`、`jq` 等讀取命令的普通檔名樣式。仍在作用的 `extendedglob`、動態樣式和未驗證的命令依原規則處理。

- **無 snapshot 與 Claude Code `! <cmd>` 原生支援**：
  - `parse_invocation` 允許沒有 `source <snapshot>` 的 Bash tool invocation，不需載入 snapshot 也能加速路由。
  - 非 Bash tool invocation（例如 Claude Code `! <cmd>` 直接指令、hook 等）由 `run_direct_sh` 處理：自動剝除開頭的 `! `（若存在），經過 parser 與 guard 檢查後直接以 `rush` 執行（保留真實結束狀態），不支援才交給 `/bin/sh`。
- **多 Agent Shell Shims（`sh` / `bash` / `zsh` -> `rush`）**：
  - 將 `sh`、`bash`、`zsh` symlink 指向 `rush` 並置於 `RUSH_SHIM_DIR`（由 Rusterm 自動建立與固定在 `PATH` 最前端）時，透過 `argv[0]` 自動進入 `run_shim` 路由模式。
  - 明確支援 `-c`、`-lc`、`-cl`、`-l -c`、**`-c -l`**（Claude Code 會以 `zsh -c -l <cmd>` / `bash -c -l <cmd>` 呼叫）及 `--`、`-` 參數終止符；經 guard 與對應方言相容性檢查後直接以 `rush` 執行，遇到不支援的旗標／語法或設了 `RUSH_SHIM_BYPASS=1` 時會 `exec` 交還真實的 `/bin/{sh,bash,zsh}`。`-c` 和其他選項一起使用時（如 `bash -ec <cmd>`、`-e -c`、`-o pipefail -c`、`-c -e`），guard 先檢查命令，再整條交還。這時執行時才知道目標的刪除會被拒絕，見 [019](docs/issues/019-bash-and-sh.md#-c-之前或同一個參數裡的選項)。

### 和 zsh 的結果

預設比對 stdout、stderr、結束狀態、工作目錄和副作用。維護者於 2026-12-31 決定移除 [agent guard 的垃圾桶規則](#guard)（[#330](https://github.com/chrischeng-c4/rush/issues/330)），`rm`、`rmdir`、`unlink` 與 zsh 一樣直接刪除。若無法確認相容，先確認 guard 允許回退，再把呼叫交給原 shell。詳見 [011](docs/issues/011-agent-mode-differs-from-zsh.md)。

- glob 沒有符合：外部指令只有那一個指令失敗（狀態 1），後面照常執行；builtin、function 與 `exec` 停掉整串。
- 預設由 Rush 產生的 zsh 錯誤保留 `(eval):N:` 等原始位置資訊。
- glob、`ls`、`sort`、`uniq` 的順序照 zsh 與系統程式，包括中日文名稱在 macOS 定序裡彼此「相等」的情況。
- `set -e` 在 zsh 的呼叫裡沒有作用（`EXIT` trap 裡除外），rush 相同。
- stdout 與 stderr 是同一個檔案或 pipe 時（Claude Code 就是如此），`wc`、`head`、`grep`、`cut`、`sed`、`cat -n` 遇到可讀檔案之後的缺檔，改用系統程式，行的順序才會相同。
- `a && b &`、`a || b &` 交給 zsh：zsh 在 shell 本身執行前面的部分。
- 名稱含 `snapshot-bash-` 的呼叫交給 bash。沒有 snapshot 而 `SHELL` 是 bash 時，只讀且 rush 能確認結果相同的請求用 bash 的規則執行，其他（含所有刪除）和 zsh 的呼叫相同，見 [019](docs/issues/019-bash-and-sh.md#claude-code-的請求使用-bash-的規則)。
- 收到 SIGHUP 時以狀態 1 結束，SIGQUIT 沒有作用，和 zsh 相同；Rush 啟動的程式仍是系統預設。

- `.zshenv` 有註解與 `. "$HOME/.cargo/env"` 以外的敘述時，整個呼叫交給 zsh。

**已知限制：** 同時執行的 process 寫出訊息的先後不保證相同。

### Agent 錯誤訊息

呼叫端可對單次 agent 呼叫設定 `RUSH_AGENT_ERRORS=json`。Rush 的檔名無匹配、命令不存在、無法執行及 guard 拒絕可各用一行 JSON 表達。例如下列模式沒有匹配檔案時，jq 尚未執行。

```json
{"source":"rush","error":"glob_no_match","line":1,"pattern":"data/*.json"}
```

單一錯誤不代表整條命令失敗。`jq -r .name data/*.json || echo recovered` 最後可以成功。工具本身的訊息、合併輸出的管線與影子比對保留原格式，不能把整份 stderr 當成 JSON。詳見 [022](docs/issues/022-agent-diagnostics.md)。

### Guard

**直接刪除（已移除垃圾桶規則）。** 維護者於 2026-12-31 決定（[#330](https://github.com/chrischeng-c4/rush/issues/330)），agent guard 下的 `rm`、`rmdir`、`unlink` 不再移到垃圾桶，也不再輸出 `rush: trash: moved …`，效果、stdout、stderr 與結束狀態都和 zsh 執行系統工具相同。原因：垃圾桶不釋放磁碟空間且持續造成困擾。已知代價：agent 刪錯的檔案無法從垃圾桶救回。環境變數 `RUSH_TRASH_DIR` 與 `RUSH_GUARD_TRASH` 已移除、不再有作用。維護者於 2027-01-01 另決定拒絕遞迴刪除包含家目錄或 Git 專案根目錄的資料夾（例如 `rm -rf ~/Repos`；放有 clone 的暫存資料夾也會被擋），而目前工作區「裡面」的子資料夾即使含有其他 Git 根目錄（如建置工具下載的原始碼、submodule）仍維持放行，已知代價是工作區內未推送的獨立 clone 會直接刪除而無法救回；詳見 [039](docs/issues/039-guard-delete-contains-protected.md)。

| 執行範圍 | 目前行為 |
|---|---|
| agent 直接刪除，目標不在拒絕清單內（含工作區外或非 Git 目錄，以及目前工作區內含其他 Git 根目錄的子資料夾） | 與 zsh 執行系統 `/bin/rm`、`/bin/rmdir`、`/bin/unlink` 相同，直接刪除，檔案永久移除。 |
| agent 嘗試刪除受保護的目標，例如 Git 專案根目錄本身、家目錄本身、包含家目錄或 Git 專案根目錄的資料夾（如 `~/Repos`）、系統路徑、`.` 與 `..` 或 `~/.Trash` 內容 | guard 拒絕，狀態 126。 |
| 交給其他 shell 執行，目標直接寫出且不在拒絕清單內 | 允許交給該 shell 執行。 |
| 交給其他 shell 執行，目標要到執行時才知道（變數、命令替換、glob 等） | guard 拒絕，狀態 126，因為無法檢查是否為受保護的目標。 |
| `git rm` 和 `git rm --cached` | 原生 Git 處理 index。通常 `git rm` 也移除工作區檔案，`--cached` 只取消追蹤。 |
| 用 `source` 或 `.` 執行的檔案，路徑直接寫出 | 和直接輸入相同，受保護目標拒絕，其餘直接刪除。命令必須由其他 shell 執行且目標執行時才知道時，guard 拒絕，狀態 126。例外見 [030](docs/issues/030-guard-sourced-files.md)。 |
| 一般 `rush -c` 或互動 REPL | 不啟用 guard，直接刪除。 |

[Guard](src/guard.rs) 會在執行前檢查語法樹和字面參數。Rush 接手執行時，還會檢查展開後的參數，例如 `rm "$file"`。受限制的間接刪除、`find -delete`、`sudo`、`git reset --hard` 等操作會被拒絕。`coproc`、`repeat N`、`time` 等保留字後面的命令用同樣的規則判斷，見 [032](docs/issues/032-guard-reserved-words.md)。`trap` 的動作、`emulate -c` 的字串與管線後面區塊裡的 shell 也會檢查，`trap 'rm -rf "$tmp"' EXIT` 不受影響。用 here-document 或 `<<<` 交給 shell 的內容和 `sh -c` 的字串相同，見 [033](docs/issues/033-guard-later-commands.md)。命令名稱或參數來自 `${NAME:-…}` 的預設值，或同一段命令裡指派的變數時，也會用那個值判斷，見 [035](docs/issues/035-guard-variables.md)。Guard 無法檢查任意腳本或其他程式內部的行為。

**`diskutil` 只放行四種唯讀形式**：`diskutil list`、`diskutil info`、`diskutil apfs list`、`diskutil apfs listSnapshots`。子指令要照這個大小寫直接寫在 `diskutil` 後面；選項只能用 `-plist`（`info` 另有 `-all`），裝置名稱等其他參數原樣傳入。其他形式、別名（例如 `information`、`ap`）、命令字串（`sh -c`、`eval`）裡的呼叫，以及由 `xargs`、`find -exec` 提供參數的呼叫仍被拒絕。命令要交給其他 shell 時，只有簡單寫法放行。詳見 [038](docs/issues/038-guard-diskutil-read-only.md)。

**遠端刪除。** 除了 `gh api` 與 `glab api` 的 `DELETE` 方法，下列形式也會被拒絕，要執行的話由使用者自己執行：

- `gh repo delete`、`glab repo delete`（含 `glab project delete`）帶跳過確認的旗標（`--yes`、`-y`、`--confirm`）。
- `gh api graphql`、`glab api graphql` 會執行的 mutation 中，頂層欄位是刪除操作。GitHub 指名稱以 `delete` 開頭；GitLab 指名稱含 `delete` 或 `destroy`（不移除資料的除外），以及少數不含這兩個字但會永久移除資料的操作（例如 `projectBlobsRemove`）。比對實際欄位名稱，不分大小寫。

guard 只判斷執行前看得到的內容，看不到時放行。Rush 自己執行命令時，會再用展開後的參數檢查一次。

**改寫或刪除遠端分支。** `git push` 帶 `--force`、`-f`、`--delete`、`-d`、`--mirror`、`--prune`、`+refspec` 或 `:分支` 會被拒絕。唯一放行的形式是每個分支都寫明完整名稱與完整 commit id（[#225](https://github.com/chrischeng-c4/rush/issues/225)），遠端分支有變動時 git 會拒絕：

```sh
git push --force-with-lease=refs/heads/<分支>:<完整 commit id> origin :refs/heads/<分支>        # 刪除
git push --force-with-lease=refs/heads/<分支>:<完整 commit id> origin <來源>:refs/heads/<分支>  # 改寫
```

- 一次可以處理多個分支，每個目的地都要有自己的 `--force-with-lease`。可加 `--atomic`、`--dry-run`（`-n`）、`--quiet`（`-q`）、`--verbose`（`-v`）、`--porcelain`、`--progress`。
- `main`、`master`、tag、短名稱和縮寫的 commit id 仍會被拒絕，也不能混用上面的強制選項。`--force` 和 `+` 會讓 git 忽略 `--force-with-lease`。
- 只放行由 rush 直接啟動的 `git push`，並以展開後的最終參數判斷，所以可以在迴圈裡用變數。刪除分支時，`--force-with-lease` 和目的地要兩個都用變數，或兩個都直接寫出；只有一邊用變數會被拒絕。變數後面接 `:` 時寫成 `${b}:…`，避免 zsh 把 `:` 後的字母當成修飾符。放在 `xargs`、`find -exec`、`sh -c`、`env` 或 `source` 的檔案裡，或整段要交給其他 shell 時，仍會被拒絕，因為參數之後還可能改變。
- 完整 commit id 是 40 個十六進位字元；使用 SHA-256 的 repo 不放行。
- 遠端的分支若是指向另一個分支的 symbolic ref，改的會是它指向的分支，guard 看不到這件事。
- guard 分不出指令是使用者以 `!` 輸入還是由 agent 執行，所以這個規則對兩者相同。預設分支不叫 `main` 或 `master` 時，guard 認不出來，請在遠端設定分支保護。

拒絕訊息是單行，有較安全的做法時會一併寫出：

- `git reset --hard`：可改用 `git reset --keep`。未提交的修改會被覆蓋時它會停下。它仍會移動目前的 branch，不保護 commit。
- `git clean -f`：可先用 `git clean -n` 列出檔案。`-f` 仍會被拒絕。

多數命令在執行前就檢查完，拒絕時整段都沒有執行。參數要展開後才知道的（例如 `git push "$opt"`），前面的命令可能已經執行，訊息結尾會加上 `; commands before it may already have run`。

guard 無法精確檢查的命令（語法 rush 不支援，或命令名稱執行時才知道），只要文字裡有受管制的字就拒絕，`echo` 的字串和 here-document 的內容也算。訊息會列出觸發的字和原因。請拆成較簡單的命令，命令名稱直接寫出來。

比對文字時會一併考慮 shell 對引號與跳脫的處理。命令名稱是萬用字元或大括號樣式、而命令要交給原 shell 時，同樣拒絕。這是盡力而為的檢查，不是沙箱。

[Claude Code 2.1.348 的無目標自測](docs/issues/020-claude-prefix-fallbacks.md)與真正的刪除分開執行。已辨識的自測只執行一次。`$(rm ...)` 也會遵守 guard 判斷（已移除垃圾桶，不再改為移到垃圾桶）。未知包裝、外部程式與腳本仍須分別確認。

### 驗證

`cargo test --locked --test agent_pipelines --test agent_find --test agent_diagnostics --test claude_rm_probe` 可檢查上述組合、選用訊息與 guard。

- `tests/agent_prefix.rs`、`tests/agent_guard.rs`：以 `tests/fixtures/claude_invocations/` 裡記錄的真實 invocation 測試路由、fallback 與 guard。
- `tests/agent_grep.rs`：多檔與遞迴搜尋和 zsh 裡的 function 比對（需要 `~/.local/bin/claude`）。因為 zsh 的檔案順序不固定，輸出按檔案分組比對。矩陣包含隨機產生的 `.gitignore` 樹。沒有 `claude` 時比對不會執行，測試輸出 `SKIPPED`。
- `tests/regex_engine.rs`（regex 引擎的兩種算法互相比對）與 `tests/long_line.rs`（長行的結果與時間）。`cargo test --release --test agent_grep -- --ignored --nocapture` 跑產生式的大型矩陣。
- `cargo run --release --example agentbench -- --check`：量測三條路徑（zsh + snapshot + `cap run`、zsh + snapshot、rush prefix 模式），rush 沒有比較快時狀態為 1。
- `sh scripts/e2e-claude.sh`：用真正的 `claude -p` 跑三個指令（rush 執行、fallback 到 zsh、被 guard 擋下），三個都符合預期才以狀態 0 結束。需要 `claude` 已登入；每次執行會用掉一點 API 額度。這個 session 只讀 project 與 local 設定（`--setting-sources`），因為使用者設定裡的 PreToolUse hook 會在指令到達 shell 之前就先擋下第三個指令。

## 從 cap 來的部分，與後續清單

[cap](https://github.com/faberline/cap) 之後會移除，它用 Rust 寫的指令要併進 rush（使用者決定，2026-12-12）。目前的狀態：

- **測試已搬進來**：`tests/cap_parity.rs` 是 cap 的 `tests/behavior_cap_command_replacement_parity.rs` 的案例與 fixture（867 個案例）。cap 以 `cap <argv>` 或 `cap run '<指令>'` 執行，這裡改成用 rush 執行同樣的指令，並與原程式比對標準輸出、標準錯誤與狀態。867 個案例在 rush 上全部相同。
- **程式沒有搬**：`grep`、`sed`、`cat -n`、`ls -l`、`head`/`tail`、`wc`、`find`、`sort`、`uniq`、`cut`、`tr` 在收到這個決定之前已經在 rush 內寫好並測過（`src/tools.rs`、`src/text.rs`），所以沒有再把 cap 的 `src/command_planner.rs`（22,638 行）裡對應的部分搬進來取代。兩者的做法也不同：cap 比對整條指令的文字，而且多數指令只在輸入夠大時才自己執行（例如檔案 1 MB 以上、目錄 1,024 個項目以上），其餘交給原程式；rush 是 shell，每個指令在語法樹上各自決定。
- **已搬的程式**：`src/captools.rs` 的 `seq`、`id`、`whoami`、`uname`、`hostname`、`env`、`printenv`、`which` 來自 cap 的 `command_planner.rs`（讀取身分、kernel 名稱、`PATH` 的部分是 cap 的程式；輸出改寫到 rush 的 `Io`，不用 `anyhow`）。與 cap 不同的地方，都是為了與系統程式完全相同：`seq 5 1` 會倒數（cap 印出空的結果）、7 位數以上與錯誤情況交給 `/usr/bin/seq`；`which` 用 `access(2)` 判斷可否執行；`env` 照 `environ` 的原樣印出。
- **沒有新的相依套件**：rush 仍然只依賴 `libc`。cap 的 planner 只用標準函式庫與 `anyhow`；之後搬程式進來時不需要 `anyhow`。

### 其他可直接執行的工具

`awk`、`xargs` 和 `du` 已有內建子集。以下工具由原程式處理，後續按工作量和 CPU 效益決定是否內建。

| cap 的指令 | cap 支援的形式 |
|---|---|
| `nl`、`rev`、`paste`、`expand`、`unexpand`、`fold`、`comm`、`join` | 檔案 1 MB 以上的常用形式 |
| `yes` | 只有 `yes \| head -n N` |

### 管線合併

**先嘗試整條合併，遇到需要獨立執行的指令就保留該邊界。** 原本的 `|` 寫法不變。Rush 會檢查每段的參數、`PATH`、函式和 guard，讓相鄰且相容的工具在同一程序內傳遞資料。

| 指令 | 可以共用程序的段落 | 組間 pipe 數 |
|---|---|---:|
| `cat f \| grep foo \| wc -l` | 三段都在 Rush 內執行 | 0 |
| `cat f \| grep foo \| /usr/bin/wc -l` | 前兩段合併，再交給外部 wc | 1 |
| `/bin/cat f \| grep foo \| wc -l` | 外部 cat 後的兩段合併 | 1 |
| `cat f \| grep foo \| /bin/cat \| sort \| uniq` | 外部 cat 前後各合併一組 | 2 |

以上假設一般文字檔、系統工具和相容的選項。合併的段落以記憶體傳遞資料。`head` 可以提早停止，`sort` 仍需收齊輸入。遇到重導、未驗證的函式或 `pipefail` 需要觀察 SIGPIPE 的位置，保留一般管線。只有尚未執行的操作可以交給別的工具。已讀取的資料只交接一次。

`--agent-coverage` 的 `fusible` 表示至少一條頂層管線可能整條合併，`fusible_edges` 估算可合併的相鄰連接總數。`RUSH_FUSE_TRACE` 可記錄實際連接的工具名稱。詳細限制、原生工具的使用和量測結果見 [023](docs/issues/023-partial-pipeline-fusion.md)。

## 支援的語法

- 簡單指令、`;`、`&`、`&&`、`||`、`!`、pipeline `|`
- 引號：`'...'`、`"..."`、`\`、`$'...'`
- 變數與參數展開：`$x`、`${x}`、`${#x}`、`${x:-w}` `${x-w}` `${x:=w}` `${x:?w}` `${x:+w}`、`${x#p}` `${x##p}` `${x%p}` `${x%%p}`、`${x/p/r}` `${x//p/r}`、`${x:off:len}`、`$1`…`${10}`、`$@ $* $# $? $$ $! $- $0`
- 指令替換 `$(...)`、`` `...` ``；算術 `$((...))`（C 的整數運算子、指定、`? :`、`**`、`++`/`--`）
- `~` 展開、欄位分割（`IFS`）、glob（`* ? [...]`）
- 重導向：`<` `>` `>>` `>|` `<>` `<&` `>&` `n>&m` `n>&-`、here-document `<<` `<<-`、`<<<`、`&>`、`&>>`
- `if`/`elif`/`else`、`for`、`while`、`until`、`case`、`{ ...; }`、`( ... )`、函式 `name() { ...; }`
- builtin：`. : [ alias break builtin cd command continue dirs echo eval exec exit export false fg bg getopts hash history jobs kill local popd printf pushd pwd read readonly return set shift source test trap true type umask unalias unset wait`
- `set -e -u -x -f`、`set -o pipefail`；`trap`（`EXIT` 和 macOS `kill -l` 的 31 個名稱；不支援 `ERR`、`DEBUG`、`RETURN`、`ZERR`，shim 和 agent 模式把用到它們的呼叫交給原本的 shell）；`trap -l`、`kill -l`

## 不支援（會明確報錯，狀態 2）

- `[[ ... ]]`、`(( ... ))`、陣列 `a=(...)`、`+=`、`function` 關鍵字、`select`
- process substitution `<(...)` `>(...)`、`|&`、`${!x}` 等其他 `${...}` 形式
- builtin `declare typeset let shopt`

script 有不支援的語法時，整份都不會執行（先完整 parse 再執行）。

## 與其他 shell 的已知差異

- script 檔會先整份 parse 再執行；語法錯誤會讓整份 script 不執行。
- `echo` 採 bash 的行為（支援 `-n -e -E`，預設不解讀 `\`）。
- 結束狀態採 bash 的慣例（例如重導向失敗是 1；`dash` 是 2）。展開錯誤（`${x?}`、除以零、`set -u`）狀態為 1，並中止整段指令。
- brace expansion（`{a,b}`）不展開，保持原樣（與 `dash` 相同）。
- 沒有 `CDPATH`。`cd` 用邏輯路徑。
- alias 只在互動模式有效，且只替換簡單指令的第一個字。
- 不是 UTF-8 的 bytes 會原樣傳給程式與檔案。`${#x}` 等字元運算與 zsh 有少數差別，見 [029](docs/issues/029-non-utf8-bytes.md)。
- pipeline 中外部程式那幾段的展開在 shell 本身執行，不在 subshell（例如 `x=1 | cmd $((x+=1))` 這類寫法的副作用會留在 shell）。
- 內建 `grep -i` 只處理 ASCII 樣式；其他情況交給 `/usr/bin/grep`。
- Agent prefix 的錯誤格式與合併輸出的限制見 [022](docs/issues/022-agent-diagnostics.md)。

## 互動模式與行編輯器

- **提示字元與終端整合**：顯示目前目錄、git branch（直接讀 `.git/HEAD`，不執行 `git`）與上一個指令的狀態顏色，並在提示字元開頭發出 `OSC 133;A`（`\x1b]133;A\x07`）供終端機標記 prompt 邊界。可用 `PS1`、`PS2` 自訂。
- **行編輯與快捷鍵（`src/editor.rs`）**：
  - 移動與編輯：方向鍵、Home/End、Delete、Ctrl-A/E/B/F/K/U/W/L/D/C、Alt-B/F、Ctrl-←/→；支援 CJK 寬字元。
  - **Bracketed paste（`?2004h`）**：自動啟用 `\x1b[?2004h` 接收多行貼上（將 `\r\n`/`\r` 轉為 `\n`），避免逐行提前送出。
  - **`Shift+Enter` 多行輸入**：辨識 `\x1b[13;2u` / `\x1b[27;2;13~` 插入換行字元，方便直接在互動編輯器編寫多行指令。
  - **Claude Code `! <cmd>` 原生支援**：頂層輸入若以 `! ` 開頭，互動迴圈會自動剝除前綴 `! ` 並直接執行指令，完整保留真實 exit code（`$?`）。
- **歷史與自動建議**：
  - **前綴過濾 `↑`/`↓`（及 `Ctrl-P`/`Ctrl-N`）**：依游標前的文字前綴過濾。順序是本 session、同一個專案（repo 或目錄）、其他；同樣的命令只出現一次。存在 `~/.rush_history`（可用 `RUSH_HISTFILE` 改路徑，設空字串不存檔）和旁邊的 `.dirs` 檔，前面有空白的命令不存，多行命令原樣叫回。詳見[命令歷史](docs/issues/034-command-history.md)。
  - **`Ctrl-R` 漸進式反向歷史搜尋**：即時過濾歷史紀錄，按 `Ctrl-R` 往更早一筆切換、`Enter` 直接執行、`→`/`End`/`Esc`/`←`/`Home` 帶回編輯區、`Ctrl-G`/`Ctrl-C` 取消。
  - **淡灰行內幽靈建議（Ghost autosuggestion）**：自動顯示最符合目前前綴的歷史後續文字，`→` / `End` 整段接受，`Opt-→` / `Ctrl-→` 接受下一個單字。
- **零子行程智慧補全（`src/complete.rs`）**：
  - 支援 `$VAR`/`${VAR}` 變數、指令與 `PATH` 執行檔、`~/` 與跳脫字元檔案路徑補全。
  - 內建情境補全：`git`（直接解析 `.git/refs/`、`packed-refs` 與 worktree `commondir`，不啟動 `git` 子行程）、`cargo`、`gh`、`gl`、`claude`/`codex`、`rush`、`cd`/`pushd`（僅資料夾）。
- **目錄堆疊與歷史 builtin（`src/builtins.rs`）**：提供 `pushd`、`popd`、`dirs`（支援 `-c -l -p -v`）與 `history`（支援 `history [N]`、`history -c`）。
- **終端機大小改變時（`SIGWINCH`）**會立刻依新寬度重畫輸入列。

### Job control

只在互動模式、且 stdin 是終端機時啟用。`rush -c` 與 script 不啟用（`fg`、`bg` 會回報 `no job control`，狀態 1）。

- 每個前景 pipeline 是一個 job，有自己的 process group，執行期間擁有終端機。Ctrl-C、Ctrl-Z 只送到這個 job，不會送到 rush。
- Ctrl-Z 暫停前景 job，rush 回到提示字元並顯示 `[n]  Stopped   <指令>`。`$?` 是 128 加訊號編號（macOS 上是 146）。
- 互動模式忽略 TERM，和 zsh、bash 相同。signal 在背景工作、`wait`、`EXIT` trap 的行為見 [011](docs/issues/011-agent-mode-differs-from-zsh.md)。
- `jobs` 列出 job；`fg [%n]` 帶回前景；`bg [%n]` 讓它在背景繼續；`kill [-訊號] %n` 送訊號給整個 job。
- `cmd &` 會成為背景 job，結束時在下一個提示字元前顯示 `[n]  Done`。
- 離開 rush 時，仍在暫停狀態的 job 會收到 `SIGHUP` 與 `SIGCONT`。

與 bash 的差異：

- job 被 Ctrl-Z 暫停後，同一行剩下的指令不會執行（例如 `sleep 100; echo done` 暫停後不會印 `done`；迴圈也會停止）。
- `$(...)` 裡的程式不會被 Ctrl-Z 暫停（shell 正在讀它的輸出）；Ctrl-C 仍然有效。
- job 訊息顯示的是整行輸入，不是個別 pipeline。
- 被訊號終止的背景 job 顯示為 `Done`，不區分 `Terminated`。
- 只認 `%n`、`%%`、`%+`；不支援 `%名稱`、`%-`、`disown`、`wait %n`。
- 在函式或 `{ ...; }` 裡，每個 pipeline 各自是一個 job；整個函式不能當成一個 job 暫停。
- `kill` 的參數沒有 `%n` 時，Rush 先檢查 signal 的名稱或編號，再交給系統的 `/bin/kill` 執行。名稱或編號錯誤時和 bash 一樣是狀態 1；沒有 pid 或 pid 不是數字時，狀態是 `/bin/kill` 的 2，bash 是 1。
- 指令執行期間預先輸入的控制鍵（例如方向鍵）由終端機的一般模式處理，不會被當成編輯鍵。

## 檔案

| 路徑 | 內容 |
|---|---|
| `src/parser.rs`、`src/ast.rs` | 語法分析 |
| `src/expand.rs`、`src/pattern.rs`、`src/arith.rs` | 展開、glob、算術 |
| `src/shell.rs` | 執行核心：pipeline、重導向、spawn |
| `src/builtins.rs` | builtin |
| `src/tools.rs`、`src/text.rs`、`src/regex.rs` | 在 process 內執行的小工具、文字工具、regex 引擎 |
| `src/captools.rs` | 從 cap 搬來的小指令：`seq`、`id`、`whoami`、`uname`、`hostname`、`env`、`printenv`、`which` |
| `src/agent.rs`、`src/guard.rs` | Agent prefix mode 的路由與 guard |
| `src/google.rs`、`src/google/`、`src/gcloud.rs`、`src/gcloud/` | Google CLI、Kubernetes 與本機 Kustomize |
| `tests/google_cli.rs`、`tests/gcloud_parity.rs`、`tests/google/`、`scripts/google-cli-parity.py` | 隔離的原版比對、模擬 API、路由及量測 |
| `src/env_boot.rs` | 零子行程 login／GUI `PATH` 與 locale 啟動初始化 |
| `src/editor.rs`、`src/complete.rs`、`src/interactive.rs` | 互動行編輯器（bracketed paste、`Ctrl-R`、幽靈建議、`Shift+Enter`）、零子行程補全與互動迴圈 |
| `tests/parity.rs` | 與 `/bin/dash`、`/bin/bash` 比對輸出與結束狀態 |
| `tests/tools.rs`、`tests/text_tools.rs` | 內建工具與系統程式比對 |
| `tests/agent_prefix.rs`、`tests/agent_guard.rs` | Agent prefix mode 的路由、fallback、guard |
| `tests/cap_parity.rs` | cap 的指令案例（867 個），以 rush 執行並與原程式比對 |
| `examples/agentbench.rs`、`scripts/e2e-claude.sh` | Agent 路徑的量測與端到端檢查 |
| `tests/features.rs` | rush 自己的行為、錯誤訊息、pty 上的互動測試 |
| `examples/bench.rs` | 量測程式 |
