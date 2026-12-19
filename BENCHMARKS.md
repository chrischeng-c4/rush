# rush 量測結果

2026-12-16 的本機量測分開報告 [agent 管線的 shell 路由](docs/issues/021-agent-pipelines.md)、[錯誤格式](docs/issues/022-agent-diagnostics.md)和[整條與局部管線合併](docs/issues/023-partial-pipeline-fusion.md)。以下保留 12 月 12 日的原始環境及量測。

量測日期：2026-12-12。量測程式：`examples/bench.rs`（只用 `libc`，以 `posix_spawn` 啟動每個 shell，用 `wait4` 取得 CPU 時間與記憶體用量）。

## 重現方式

```bash
CARGO_TARGET_DIR=/tmp/cargo-target/rush-main cargo build --release --example bench
```

```bash
/tmp/cargo-target/rush-main/release/examples/bench > result.md
```

`BENCH_RUNS=<n>` 可改每個項目的次數（預設 200）。在 repo 根目錄執行。

## 結論

與同一台機器上的 `/bin/dash`、`/bin/bash`（3.2.57）、`/bin/zsh`（5.9）比較，25 個 `-c` 指令的 wall time 幾何平均：

| 相對於 rush | 第一輪 | 第二輪 |
|---|---:|---:|
| bash | 慢 1.31 倍 | 慢 1.29 倍 |
| zsh（讀 `~/.zshenv`） | 慢 1.91 倍 | 慢 1.91 倍 |
| `zsh -f` | 慢 1.85 倍 | 慢 1.85 倍 |
| dash | 慢 1.07 倍 | 慢 1.06 倍 |
| rush 關閉內建工具（`RUSH_EXTERNAL=1`） | 慢 1.25 倍 | 慢 1.26 倍 |

**rush 比較快的情況**

- 指令是內建工具能處理的（`cat`、`ls`、`wc -l`、`head`、`tail`、固定字串的 `grep`、`mkdir`、`touch`、`basename`）：比 bash 快 1.2–2.4 倍，比 zsh 快 1.9–3 倍。
- `$(...)`：10 次 `x=$(echo $i)` 比 bash 快 3.6 倍、比 dash 快 2.9 倍（不 fork）。
- 連續執行外部程式（10 次 `/usr/bin/true`）：比 bash 快約 1.5 倍（`posix_spawn` 加上 `PATH` 快取）。
- builtin 迴圈（2000 次 `while`）：比 dash 快 1.4 倍、比 bash 快 2 倍。
- 互動模式啟動（無設定檔，從啟動到第一個指令的輸出）：rush 約 4 ms，`zsh -f` 約 12–13 ms，`bash --norc` 5–15 ms。

**rush 比較慢或沒有優勢的情況**

- **純啟動**（`true`、`echo hello`、`if [ ... ]` 這類不需要外部程式的短指令）：rush 約 2.2 ms，bash 約 1.6 ms，dash 約 1.2 ms。rush 比 bash 慢約 0.5 ms，比 dash 慢約 1 ms。原因：`/bin/dash`、`/bin/bash` 是 Apple 內建的執行檔，啟動較便宜（自行編譯的空白 C 程式也比 `/usr/bin/true` 慢約 0.5 ms）；Rust 標準函式庫再多約 0.3 ms。已做的處理：跳過 Rust runtime 啟動程序、移除多餘的 `libiconv` 連結。
- **只跑一個內建工具不處理的外部程式**（例如 `sed`）：rush 3.6 ms，bash 3.0 ms，dash 2.5 ms。同樣是啟動成本的差距。
- **記憶體**：rush 約 2.0 MiB，與 bash（2.05）相當，比 zsh（2.5）少，比 dash（0.98）多一倍。
- **按鍵回應**：三者中位數都在 0.1 ms 以下，rush 與 zsh 相當，沒有實質差距。
- 整體而言 **dash 與 rush 接近**（幾何平均只差 6–7%）：dash 贏在啟動，rush 贏在省掉 process。

**使用者設定檔的影響**：`zsh -i -c exit` 在這台機器要 1.6–4.5 秒（時間花在 `~/.zshrc`，不是 zsh 本身；`zsh -f` 只要幾毫秒）。rush 目前沒有 `~/.rushrc`，所以 2.5–7 ms 這個數字只代表「沒有設定檔的 rush」，不是對等比較。

## Agent path：Claude Code 實際執行指令的路徑

前面各節量的是 `<shell> -c '<指令>'`。Claude Code 實際上不是這樣呼叫：每個 Bash tool call 是 `zsh -c '<invocation>'`，invocation 先 `source` 一份 shell snapshot（這台機器約 219 KB），再 `eval` 指令，最後把工作目錄寫到檔案。這台機器另外用 `cap run` 包了一層。這一節量的是這條路徑（2026-12-12，macOS，Apple M1 Max；invocation 是 Claude Code 透過 `CLAUDE_CODE_SHELL_PREFIX` 實際傳給 prefix 的形式，見 `tests/fixtures/claude_invocations/prefix-echo.inv`）。

重現：

```sh
CARGO_TARGET_DIR=/tmp/cargo-target/rush-main cargo run --release --example agentbench -- --check
```

三條路徑，每個指令每條路徑各 60 次，輪流執行，取中位數：

1. `zsh` + snapshot + `cap run '<指令>'`（這台機器目前的做法）
2. `zsh` + snapshot + 指令
3. `rush --agent-prefix '<invocation>'`（`CLAUDE_CODE_SHELL_PREFIX` 指向 rush 時的路徑）

`--check` 在路徑 3 的整體中位數沒有低於路徑 1 時以狀態 1 結束。這一次的結果是通過（狀態 0）。

#### CPU time for one call (ms, median)

| command | 1: zsh + snapshot + cap run | 2: zsh + snapshot | 3: rush --agent-prefix |
|---|---:|---:|---:|
| `true` | 16.75 | 12.91 | 2.27 |
| `echo hello` | 16.60 | 12.86 | 2.32 |
| `cat notes.txt` | 15.14 | 14.89 | 2.32 |
| `sed -n '100,140p' big.txt` | 16.64 | 15.02 | 2.44 |
| `grep -n needle big.txt` | 21.96 | 22.59 | 2.52 |
| `cat big.txt \| grep -n needle \| head -5` | 30.31 | 27.09 | 4.23 |
| `ls` | 16.84 | 14.93 | 2.37 |
| `git status --short` | 33.51 | 22.73 | 11.22 |
| **all calls** | **17.28** | **15.18** | **2.47** |

check: path 3 (2.47 ms) is below path 1 (17.28 ms)

#### Wall time for one call (ms, median)

| command | 1: zsh + snapshot + cap run | 2: zsh + snapshot | 3: rush --agent-prefix |
|---|---:|---:|---:|
| `true` | 22.03 | 16.57 | 4.86 |
| `echo hello` | 21.19 | 16.15 | 5.04 |
| `cat notes.txt` | 18.12 | 18.21 | 3.77 |
| `sed -n '100,140p' big.txt` | 23.72 | 18.39 | 4.88 |
| `grep -n needle big.txt` | 26.75 | 28.99 | 5.03 |
| `cat big.txt \| grep -n needle \| head -5` | 36.29 | 30.26 | 6.60 |
| `ls` | 21.54 | 19.34 | 5.03 |
| `git status --short` | 47.71 | 38.28 | 20.77 |
| **all calls** | **28.57** | **24.45** | **5.34** |

這一次量測時機器很忙（load average 約 6–13），wall time 比較高；CPU time 在三次量測間穩定（全部呼叫的中位數 2.47–2.63 ms），比較以 CPU time 為準。

讀法：

- rush 自己執行的單一指令（`true`、`echo`、`cat`、`sed`、`ls`、`grep`）：CPU 約 2.3–2.5 ms，路徑 1 約 15–22 ms。省下的是 zsh 啟動、載入 snapshot、以及 `cap run` 那一層。
- `git status`：rush 仍要啟動 `git`，所以是 11.2 ms 對 33.5 ms。
- **`cat big.txt | grep -n needle | head -5`**（讀 stdin 的 `grep`）：CPU 4.23 ms，路徑 1 是 30.31 ms；wall 6.60 ms 對 36.29 ms。
- **`grep -n needle big.txt`** 由 rush 執行：CPU 2.52 ms，路徑 1 是 21.96 ms；wall 5.03 ms 對 26.75 ms。這台機器的 snapshot 裡 `grep` 有兩個定義：`alias -- grep='grep --color=auto --exclude-dir={...}'`，以及 Claude Code 自己產生的 `function grep`。那個 function 在大多數情況下執行 Claude Code 內建的 ugrep（`ARGV0=ugrep <claude 執行檔>`），結果與 `/usr/bin/grep` 不完全相同。所以 rush 只接手兩種形式：**搜尋單一個一般文字檔**，與**讀 stdin 的搜尋**（`… | grep`、`grep … < 檔案`）；旗標與樣式都在比對過結果相同的範圍內；其他形式照舊交給 zsh。條件與 Claude Code 改版時要做的事見 README 的「Claude Code 的 `function grep`」。讀 stdin 的條件包括：內容是合法的 UTF-8、不含 binary 或 CRLF、結尾是換行、大小 16 MB 以內，pipe 的內容要在 100 ms 內讀完；不符合時只有那一個 `grep` 交給 zsh。有些指令在路由時就整條交給 zsh（`-q`、`-m`、`-l` 而且 stdin 可能和後面的指令共用；`pipefail` 加上讀 stdin 的 `grep`；`trap` 裡的 `grep`），見 README。
- 接手範圍的依據：每種 locale 44,064 個 `grep` 指令，寫法有 19 種（單一檔案、`cat 檔 | grep`、`grep < 檔`、pipeline 中段、`cd sub && …` 等），旗標組合與樣式各有多個，在 `LC_ALL` 未設（C）與 `en_US.UTF-8` 兩種 locale 下各跑一次。rush 接手其中 34,608 個，其中 12,431 個在讀到輸入之後把那個 `grep` 交回 zsh（binary、CRLF、非 ASCII 等）。接手的指令，stdout、stderr、結束狀態與 zsh 經 snapshot 的 `function grep` 全部相同：兩種 locale 都是 0 個差異。另有 19 條邊界案例（`edge.py`）與 26 條（`edge2.py`，含 `head`/`sed q` 提早結束後接 `cat`/`wc`、MULTIOS、`|&` 等），兩種 locale 都跑。`edge.py` 全部相同；`edge2.py` 有 25 條相同，唯一不同的 `echo x >> o.txt >> o2.txt; cat o.txt` 是比對方法造成的（zsh 先跑，累加到前一次留下的檔案），不是 rush 的差異。比對對象是 Claude Code 2.1.346 產生的 function。
- **矩陣沒有涵蓋「大輸入加上提早結束」**：矩陣有約 900 KB 的輸入，但指令裡沒有在提早結束的 `grep` 後面再讀同一個 stdin，也沒有開 `pipefail`，所以沒有看到這兩類差異。這部分由 `tests/agent_prefix.rs` 的 `GREP_SHARED_CASES`、`GREP_PIPEFAIL_CASES`、`GREP_OWN_INPUT_CASES` 與 zombie 檢查負責（用約 700 KB 的輸入）。已知仍不同的情況見 README 的「已知差異：上游的副作用」。
- `find` 也是 Claude Code 產生的 function（內建 bfs），這次沒有動，照舊走 zsh。

### 階段 3 加入的內建工具在這條路徑上的數字

同一種 invocation，CPU 時間（ms，60 次的中位數），在一個有 `f.txt`（6 行）與 `big.txt`（30000 行，0.8 MB）的 Git 目錄裡。兩邊的 stdout 與結束狀態都相同；「rush」那幾列另外以 `RUSH_TOOL_STRICT=1` 確認沒有啟動外部程式。

| 指令 | 2: zsh + snapshot | 3: rush prefix 模式 | route |
|---|---:|---:|---|
| `sed -n '100,140p' big.txt` | 20.79 | 4.33 | rush |
| `sed 's/alpha/A/' f.txt` | 18.78 | 3.77 | rush |
| `cat -n f.txt` | 20.85 | 4.04 | rush |
| `wc -w f.txt` | 21.06 | 4.04 | rush |
| `head -n 2 f.txt big.txt` | 19.17 | 4.16 | rush |
| `sort f.txt \| uniq -c` | 23.22 | 5.32 | rush |
| `cut -d' ' -f2 f.txt` | 20.34 | 3.80 | rush |
| `tr a-z A-Z < f.txt` | 19.09 | 3.39 | rush |
| `command grep -n 'line 2999[0-9] ' big.txt` | 29.55 | 9.28 | rush |
| `command grep -rn foo .` | 26.71 | 5.53 | rush |
| `command ls -l` | 21.59 | 5.04 | rush |
| `command find . -name '*.txt'` | 20.70 | 4.24 | rush |
| `grep -n 'line 2999[0-9] ' big.txt` | 29.13 | 32.46 | zsh（量測當時；現在是 rush，見上面 `grep` 的說明） |
| `ls -l` | 21.60 | 25.47 | zsh（量測當時；現在是 rush，見上面 `ls` 的說明） |
| `find . -name '*.txt'` | 32.64 | 35.31 | zsh |

這張表與上面三條路徑的表不是同一次執行，絕對值不能互相比較；同一列內的兩個數字是輪流量的。

### 從 cap 搬來的小指令

`rush -c '<指令>'` 的 CPU 時間（ms，60 次的中位數，release build，環境沒有 `DYLD_*`）。「in-process」那一欄另外以 `RUSH_TOOL_STRICT=1` 確認沒有啟動外部程式；「外部程式」是同一個 rush 加上 `RUSH_EXTERNAL=1`。

| 指令 | rush（in-process） | rush（外部程式） | `zsh -c` |
|---|---:|---:|---:|
| `seq 1000` | 2.92 | 4.23 | 4.62 |
| `id` | 3.40 | 5.25 | 6.03 |
| `id -un` | 3.01 | 4.44 | 4.81 |
| `whoami` | 3.09 | 4.93 | 5.42 |
| `uname -a` | 2.55 | 3.69 | 4.21 |
| `hostname` | 2.51 | 3.87 | 4.25 |
| `env` | 2.61 | 3.69 | 4.30 |
| `printenv HOME` | 2.60 | 3.85 | 4.27 |
| `which git` | 2.63 | 3.82 | 3.12 |

每個指令省下一次 process 建立，約 1.1–1.9 ms。`zsh -c which` 是 zsh 的 builtin，所以那一格沒有啟動程式。

Agent path 上同樣的指令（CPU 時間 ms，40 次的平均；invocation 與上面的表相同）：

| 指令 | 2: zsh + snapshot | 3: rush prefix 模式 | route |
|---|---:|---:|---|
| `seq 1 20` | 16.62 | 2.80 | rush |
| `id -un` | 16.37 | 3.17 | rush |
| `whoami` | 16.99 | 3.24 | rush |
| `hostname` | 16.21 | 2.75 | rush |
| `uname -a` | 16.20 | 4.04 | rush |
| `printenv HOME` | 16.18 | 4.30 | rush |
| `env` | 16.47 | 4.24 | rush |
| `which git` | 13.55 | 15.93 | zsh |

`uname`、`printenv`、`env` 在這條路徑上是外部程式：prefix 模式套用了 snapshot 的 `PATH`，shell 的環境就不再是 process 的環境。`which` 在 zsh 是 builtin（會回報 alias 與 function），所以走 zsh。`env` 在兩條路徑上的差別只有 zsh 自己加的 `OLDPWD` 與 `_`。

### 是否加入 `regex` crate

結論：**不加**。`grep`、`sed` 用自己寫的引擎（`src/regex.rs`，Thompson NFA，POSIX leftmost-longest）。

量測方式：在 `/tmp` 下建一個只做「編譯樣式、逐行比對一個檔案」的小程式，連結 `regex` 1.13（`default-features = false`，features `std`、`perf`、`unicode-perl`），release 設定與 rush 相同（LTO、`panic = "abort"`、strip）。各 200 次，取中位數，`LC_ALL=C`。

| 情況 | rush 內建 `grep -E` | `regex` crate 的小程式（沒有 shell） | `/usr/bin/grep -E`（沒有 shell） | rush 啟動 `/usr/bin/grep` |
|---|---:|---:|---:|---:|
| 6 行的檔案，樣式 `fo+\|zeta`：wall | 4.96 | 5.37 | 4.27 | 7.23 |
| 同上：CPU | 3.00 | 2.86 | 2.26 | 4.49 |
| 30000 行（0.8 MB），樣式 `line 2999[0-9] \|7777`：wall | 10.61 | 6.17 | 19.20 | 22.71 |
| 同上：CPU | 8.55 | 4.23 | 17.10 | 19.52 |

（同一次量測中 `rush -c true` 是 wall 4.19 ms、CPU 2.51 ms。）

- **啟動**：小檔案時兩者相當（CPU 3.00 對 2.86 ms，而且那個小程式沒有 shell 的啟動成本）。agent 的指令大多是小輸入，這是主要情況。
- **大檔案**：`regex` crate 比自己的引擎快一倍（4.2 對 8.6 ms）；自己的引擎仍比系統的 `grep` 快一倍。
- **大小**：只含 `regex` 的小程式是 998 KB；整個 rush 是 785 KB。加入後 rush 會超過兩倍大。
- **語意**：`regex` crate 是 leftmost-first，POSIX 的 `grep -o`、`sed s///` 要 leftmost-longest；它也沒有 BRE。兩者都得另外轉換，而且轉換後仍要逐項與系統程式比對。

所以目前的取捨是：啟動沒有差別、大小與語意不利，不加。如果之後大檔案的 `grep` 成為主要成本，再重新量。

## 沒有量測的部分

- 真實終端機 app 上的畫面更新延遲（這裡只量到 pty 上 shell 回寫 bytes 的時間）。
- Linux。所有數字都來自 macOS（Darwin 27.2，Apple M1 Max）。
- 長時間執行的互動 session 的記憶體變化。
- 有 `~/.rushrc` 時的 rush 啟動時間；有補全與 plugin 的 zsh 在 pty 上的按鍵回應。
- 大型 script（上千行）的 parse 與執行時間。
- 透過真正的 Claude Code session 執行時的端到端差異：「Agent path」一節量的是記錄下來的 invocation 形式，不含 Claude Code 本身與 hook 的時間。`scripts/e2e-claude.sh` 用真正的 `claude -p` 檢查行為（2026-12-12 執行，狀態 0），不量時間。Codex 沒有量。

## 量測環境的限制

量測時這台機器同時有其他工作在跑（load average 10–27）。每個項目內各 shell 是輪流執行的，所以**同一列內的比較有效**；但不同列之間的絕對值不能互相比較（例如第二輪中段幾列的數字整列偏高）。兩輪的幾何平均比值一致（見上表）。下面是第二輪的完整輸出；互動模式那一段在第二輪結束前受到負載升高影響，所以另外附上第一輪的互動數字。

---

## 第二輪完整輸出

- machine: Darwin 27.2.0 arm64
- cpu: Apple M1 Max
- rush: rush 0.1.0
- bash: GNU bash, version 3.2.57(1)-release (arm64-apple-darwin26)
- zsh: zsh 5.9 (arm64-apple-darwin26.0)
- runs for each command and shell: 200 (after 10 warm-up runs), in turn, one shell after the other
- each run is `<shell> -c '<command>'` with the standard streams on /dev/null
- floor: starting `/usr/bin/true` with no shell takes 1.05 ms (median)

#### Non-interactive: `<shell> -c '<command>'`

#### Wall time, median (ms, lower is better)

| command | rush | rush, tools off | dash | bash | zsh | zsh -f |
|---|---:|---:|---:|---:|---:|---:|
| `true` | 2.18 | 2.10 | **1.21** | 1.63 | 3.04 | 2.94 |
| `echo hello` | 2.24 | 2.13 | **1.23** | 1.65 | 3.07 | 3.00 |
| `/usr/bin/true` | 3.26 | 3.19 | **2.20** | 2.66 | 4.22 | 4.01 |
| `cat small.txt` | **2.26** | 3.40 | 2.34 | 2.84 | 4.40 | 4.24 |
| `ls src` | **2.32** | 3.50 | 2.44 | 2.93 | 4.54 | 4.38 |
| `wc -l small.txt` | **2.24** | 3.38 | 2.36 | 2.85 | 4.39 | 4.22 |
| `head -n 20 big.txt` | **2.73** | 4.22 | 3.03 | 3.62 | 5.42 | 5.15 |
| `tail -n 5 big.txt` | **2.99** | 4.33 | 3.07 | 3.70 | 5.60 | 5.27 |
| `grep -n foo small.txt` | **2.73** | 4.33 | 3.16 | 3.73 | 5.53 | 5.21 |
| `grep -c pattern42 big.txt` | **2.94** | 7.34 | 6.42 | 6.97 | 8.68 | 8.42 |
| `mkdir -p out/a/b && touch out/a/b/f` | **2.30** | 4.47 | 3.99 | 5.15 | 6.24 | 6.01 |
| `sed -n 2p small.txt` | 3.62 | 3.56 | **2.47** | 2.97 | 4.63 | 4.48 |
| `cat small.txt \| grep foo \| wc -l` | **3.72** | 4.52 | 4.43 | 4.92 | 7.17 | 6.81 |
| `ls src \| head -5` | **3.34** | 4.17 | 3.79 | 4.42 | 6.38 | 5.98 |
| `sed -n 2p small.txt \| tr a-z A-Z` | 4.27 | 4.20 | **3.89** | 4.43 | 6.50 | 6.16 |
| `cd src && ls \| wc -l` | **5.51** | 8.79 | 7.92 | 8.44 | 13.64 | 13.07 |
| `x=$(basename /a/b/c.txt .txt); echo $x` | **5.12** | 8.31 | 7.54 | 10.05 | 13.15 | 13.65 |
| `n=$(wc -l < small.txt); echo $n` | 3.80 | 3.70 | **3.37** | 4.51 | 5.64 | 5.49 |
| `x=$(cat small.txt); echo ${#x}` | **5.12** | 10.04 | 7.18 | 8.08 | 13.48 | 12.84 |
| `x=$(sed -n 2p small.txt); echo $x` | 12.12 | 12.31 | **10.03** | 12.37 | 17.63 | 17.27 |
| `if [ -f small.txt ] && [ -d src ]; then echo yes; fi` | 2.99 | 2.94 | **1.75** | 2.28 | 5.47 | 5.12 |
| `for f in src/*.rs; do case $f in *7.rs) echo $f;; esac; done` | 2.73 | 2.61 | **1.62** | 2.05 | 4.27 | 4.20 |
| `i=0; while [ $i -lt 2000 ]; do i=$((i+1)); done; echo $i` | 4.19 | **3.98** | 5.92 | 8.65 | 7.49 | 7.31 |
| `for i in 1 2 3 4 5 6 7 8 9 10; do x=$(echo $i); done` | 2.67 | **2.39** | 7.70 | 9.69 | 11.85 | 11.52 |
| `for i in 1 2 3 4 5 6 7 8 9 10; do /usr/bin/true; done` | 13.13 | **13.00** | 18.92 | 20.52 | 22.21 | 21.93 |

#### CPU time (user + system, the shell and the programs it waits for), median (ms)

| command | rush | rush, tools off | dash | bash | zsh | zsh -f |
|---|---:|---:|---:|---:|---:|---:|
| `true` | 1.57 | 1.50 | **0.90** | 1.17 | 1.74 | 1.67 |
| `echo hello` | 1.60 | 1.51 | **0.92** | 1.18 | 1.77 | 1.72 |
| `/usr/bin/true` | 2.46 | 2.40 | **1.70** | 2.00 | 2.68 | 2.56 |
| `cat small.txt` | **1.64** | 2.54 | 1.80 | 2.14 | 2.81 | 2.71 |
| `ls src` | **1.68** | 2.64 | 1.91 | 2.23 | 2.93 | 2.83 |
| `wc -l small.txt` | **1.62** | 2.54 | 1.82 | 2.15 | 2.82 | 2.69 |
| `head -n 20 big.txt` | **1.97** | 3.18 | 2.31 | 2.71 | 3.51 | 3.37 |
| `tail -n 5 big.txt` | **2.21** | 3.28 | 2.36 | 2.80 | 3.63 | 3.47 |
| `grep -n foo small.txt` | **1.97** | 3.29 | 2.44 | 2.82 | 3.61 | 3.45 |
| `grep -c pattern42 big.txt` | **2.25** | 6.42 | 5.78 | 6.13 | 6.92 | 6.71 |
| `mkdir -p out/a/b && touch out/a/b/f` | **1.68** | 3.60 | 2.08 | 4.05 | 3.09 | 2.96 |
| `sed -n 2p small.txt` | 2.73 | 2.69 | **1.91** | 2.26 | 2.99 | 2.89 |
| `cat small.txt \| grep foo \| wc -l` | **3.14** | 5.75 | 6.24 | 6.81 | 7.81 | 7.62 |
| `ls src \| head -5` | **2.57** | 4.39 | 4.42 | 4.97 | 5.84 | 5.62 |
| `sed -n 2p small.txt \| tr a-z A-Z` | 4.46 | **4.41** | 4.46 | 4.89 | 5.86 | 5.72 |
| `cd src && ls \| wc -l` | **3.28** | 6.17 | 6.27 | 6.80 | 8.90 | 8.61 |
| `x=$(basename /a/b/c.txt .txt); echo $x` | **2.59** | 4.84 | 4.06 | 5.61 | 6.89 | 6.53 |
| `n=$(wc -l < small.txt); echo $n` | 2.98 | 2.92 | **2.58** | 3.46 | 3.75 | 3.66 |
| `x=$(cat small.txt); echo ${#x}` | **2.45** | 5.99 | 4.10 | 4.90 | 6.92 | 6.72 |
| `x=$(sed -n 2p small.txt); echo $x` | 8.20 | 8.15 | **5.89** | 7.41 | 9.13 | 8.74 |
| `if [ -f small.txt ] && [ -d src ]; then echo yes; fi` | 2.04 | 1.98 | **1.23** | 1.57 | 2.66 | 2.55 |
| `for f in src/*.rs; do case $f in *7.rs) echo $f;; esac; done` | 2.01 | 1.90 | **1.20** | 1.50 | 2.68 | 2.64 |
| `i=0; while [ $i -lt 2000 ]; do i=$((i+1)); done; echo $i` | 3.42 | **3.24** | 5.48 | 8.01 | 5.85 | 5.79 |
| `for i in 1 2 3 4 5 6 7 8 9 10; do x=$(echo $i); done` | 1.90 | **1.73** | 5.92 | 7.04 | 8.05 | 7.80 |
| `for i in 1 2 3 4 5 6 7 8 9 10; do /usr/bin/true; done` | 11.35 | 11.21 | 14.83 | 15.91 | 5.66 | **5.47** |

#### Peak memory of the shell process (commands with no external program), median (MiB)

| command | rush | rush, tools off | dash | bash | zsh | zsh -f |
|---|---:|---:|---:|---:|---:|---:|
| `true` | 1.97 | 1.97 | **0.98** | 2.05 | 2.48 | 2.41 |
| `echo hello` | 1.97 | 1.97 | **0.98** | 2.05 | 2.48 | 2.41 |
| `if [ -f small.txt ] && [ -d src ]; then echo yes; fi` | 2.00 | 2.00 | **0.98** | 2.06 | 2.53 | 2.48 |
| `for f in src/*.rs; do case $f in *7.rs) echo $f;; esac; done` | 2.11 | 2.11 | **1.00** | 2.11 | 2.64 | 2.64 |
| `i=0; while [ $i -lt 2000 ]; do i=$((i+1)); done; echo $i` | 2.09 | 2.09 | **1.03** | 2.09 | 2.55 | 2.53 |

#### Wall time relative to rush (geometric mean over all commands; above 1 means slower than rush)

| shell | ratio |
|---|---:|
| rush, tools off | 1.26 |
| dash | 1.06 |
| bash | 1.29 |
| zsh | 1.91 |
| zsh -f | 1.85 |

#### Interactive mode (on a pseudo-terminal, no user configuration)

| shell | start to first command output, median ms | keystroke echo, median ms | keystroke echo, p95 ms | peak memory MiB |
|---|---:|---:|---:|---:|
| `rush -i` | 4.1 | 0.026 | 0.052 | 2.0 |
| `zsh -f -i` | 12.4 | 0.027 | 0.050 | 3.0 |
| `bash --norc -i` | 15.2 | 0.084 | 1.165 | 2.5 |

#### Start of an interactive shell with the user's own configuration (`-i -c exit`, ms)

| shell | median | note |
|---|---:|---|
| `rush -i -c exit` | 7.0 | no ~/.rushrc exists on this machine |
| `zsh -i -c exit` | 4529.9 | reads the user's ~/.zshenv and ~/.zshrc |
| `bash -i -c exit` | 5.6 | reads the user's ~/.bashrc if there is one |

---

## 第一輪的互動模式數字


| shell | start to first command output, median ms | keystroke echo, median ms | keystroke echo, p95 ms | peak memory MiB |
|---|---:|---:|---:|---:|
| `rush -i` | 4.2 | 0.041 | 0.212 | 2.0 |
| `zsh -f -i` | 13.3 | 0.026 | 0.062 | 3.0 |
| `bash --norc -i` | 5.0 | 0.029 | 0.087 | 2.5 |

### Start of an interactive shell with the user's own configuration (`-i -c exit`, ms)

| shell | median | note |
|---|---:|---|
| `rush -i -c exit` | 2.5 | no ~/.rushrc exists on this machine |
| `zsh -i -c exit` | 1605.5 | reads the user's ~/.zshenv and ~/.zshrc |
| `bash -i -c exit` | 2.7 | reads the user's ~/.bashrc if there is one |

## 多檔與遞迴的 `grep`

量測於 2026-12-13，這台機器，真實的 snapshot，三種執行方式輪流 11 次取中位數。CPU 是 user+sys，含子 process；單位 ms，格式是「CPU / 經過時間」。「zsh」是整條指令由 zsh 執行；「之前」是 rush 開始支援多檔搜尋之前的版本。量測時機器負載高（load average 30–85），經過時間的變動很大，比較以 CPU 時間為準。腳本不是 `examples/agentbench.rs`。

| 情況 | zsh | 之前 | 現在 | 現在由誰搜尋 |
|---|---:|---:|---:|---|
| 21 檔的樹，`-n` 4 個檔案，1 個有匹配 | 29.0 / 47.7 | 34.0 / 73.3 | 6.9 / 12.6 | rush |
| 同上，2 個檔案有匹配 | 28.1 / 41.1 | 32.1 / 46.4 | 5.4 / 9.5 | rush |
| 同上，`-l` | 27.5 / 37.8 | 33.4 / 47.1 | 5.5 / 9.2 | rush |
| 21 檔的樹，`-rn`，2 個檔案有匹配 | 28.3 / 38.7 | 34.0 / 50.1 | 6.1 / 10.4 | rush |
| 3000 檔，`-rn`，1 個檔案有匹配 | 118.3 / 68.4 | 136.1 / 78.8 | 62.9 / 72.9 | rush |
| 3000 檔，`-rn`，沒有匹配 | 143.1 / 83.5 | 142.4 / 83.9 | 69.2 / 77.7 | rush |
| 3000 檔，`-rn`，第二個匹配很晚才出現 | 130.1 / 75.7 | 131.0 / 81.4 | 59.9 / 66.4 | rush |
| 3000 檔，`-rn`，每個檔案都匹配 | 150.2 / 130.4 | 164.9 / 136.6 | 74.4 / 133.3 | rush |
| 同上，`\| head -5` | 33.5 / 43.7 | 37.8 / 56.0 | 11.4 / 17.3 | rush |
| 3000 檔，`-rc` | 140.6 / 94.1 | 153.5 / 104.7 | 65.9 / 85.6 | rush |
| 3000 檔，`-rl` | 129.9 / 90.4 | 141.1 / 107.0 | 64.0 / 80.8 | rush |
| 3000 檔，`-rn`，regex | 135.1 / 86.6 | 145.2 / 94.8 | 69.1 / 90.0 | rush |
| 3000 檔，`-rn -i` | 146.4 / 97.6 | 143.1 / 114.8 | 72.7 / 95.2 | rush |
| 3000 檔，glob 給出全部檔案 | 201.4 / 146.2 | 203.3 / 144.2 | 115.1 / 149.6 | rush |
| 3000 檔，有 `.gitignore` | 149.0 / 90.5 | 149.2 / 93.6 | 57.8 / 78.8 | rush |
| 15000 檔，`-rn` | 620.3 / 328.8 | 624.2 / 332.4 | 354.4 / 978.5 | rush |
| 15000 檔，`\| head -5` | 32.6 / 41.8 | 35.8 / 48.8 | 21.9 / 28.7 | rush |
| 22 檔，其中 1 個的匹配行不是 UTF-8 | 28.5 / 37.3 | 32.0 / 44.6 | 31.8 / 41.5 | zsh |

15000 檔的 `-rn`：CPU 是 zsh 的 57%，經過時間約 3 倍（rush 只用一個執行緒）。最後一列是 rush 讀到一半才交給 zsh 的情況，比 zsh 慢。

### 2026-12-19：輸出前先列完資料夾（#44）

修正前 rush 邊列資料夾邊輸出，列到一半要交給 zsh 時，整個搜尋重跑一次，輸出重複。現在先列完再輸出。release 版，經 `rush --agent-prefix` 與 snapshot 的 `function grep`，三者隨機交錯，取中位數，格式是「CPU / 經過時間」ms。機器有其他工作（load average 25–65），幾個百分點的差距是雜訊。

| 情況 | 次數 | 修正前 | 修正後 | zsh |
|---|---:|---:|---:|---:|
| 小型 repo（`src`、`tests`、`docs`）`-rn`，有匹配 | 120 | 18.4 / 20.7 | 18.2 / 20.4 | 33.7 / 24.4 |
| 同上，沒有匹配 | 120 | 13.8 / 15.9 | 13.6 / 16.0 | 33.9 / 25.2 |
| 15000 檔 `-rn`，1 個匹配 | 30 | 373.8 / 384.4 | 364.4 / 368.0 | 770.3 / 215.6 |
| 15000 檔 `-rn`，全部匹配 | 30 | 316.9 / 319.6 | 328.0 / 332.4 | 701.7 / 237.9 |
| 15000 檔 `\| head -1` | 20 | 45.3 / 47.3 | 53.4 / 55.8 | 18.5 / 19.0 |
| 100000 檔 `\| head -1` | 10 | 42.1 / 44.1 | 113.4 / 115.7 | 18.3 / 19.4 |
| 100000 檔 `-rq` | 10 | 1982.9 / 2014.7 | 2003.0 / 2325.8 | 21.5 / 28.0 |
| 100000 檔 `-rn`，全部匹配 | 7 | 2570.2 / 2724.1 | 2528.7 / 2608.6 | 5238.8 / 1918.6 |

代價：下游很早就結束時（`head`），現在要付整棵樹的列舉成本，100000 檔約多 70 ms。其他情況列舉的工作和原本相同，只是順序提前。`-rq` 在匹配之後仍檢查其餘檔案，修正前後都是如此。

### 很長的一行

一行 `aaa…ac`，經過時間 ms（rush 5 次中位數，系統工具 1 次；`rush -c`，load average 32）。「系統」是 `/bin/sh` 執行同一個指令。「修改前」是 regex 引擎改為線性之前。

| 指令 | 字元數 | rush | 系統 | 修改前 |
|---|---:|---:|---:|---:|
| `grep -c 'a*b'` | 20,000 | 8.8 | 12.4 | 6219 |
| 同上 | 150,000 | 29.6 | 25.5 | 超過 30 秒 |
| 同上 | 1,000,000 | 104.5 | 37.6 | 超過 30 秒 |
| `grep -E -o 'a+b\|a'` | 20,000 | 10.0 | 10046 | 6419 |
| 同上 | 1,000,000 | 213.9 | 超過 60 秒 | 超過 30 秒 |
| `sed 's/a*b/X/'` | 20,000 | 9.5 | 13.7 | 6140 |
| 同上 | 1,000,000 | 132.3 | 37.6 | 超過 30 秒 |

### 短行（確認沒有變慢）

12 萬行短行，每個樣式比較引擎修改前後執行的指令數（`/usr/bin/time -l`，5 次取最小；機器負載高時比 CPU 時間穩定）。

| 指令 | 指令數（後 / 前） |
|---|---:|
| `grep -c 'value_[0-9]*'` | 0.96 |
| `grep -c 'zzz[0-9]*q'` | 0.99 |
| `grep -c '.*common.*text'` | 1.03 |
| `grep -c '^line.*;$'` | 1.04 |
| `grep -E -c '(foo\|bar)\.(baz\|bar)\('` | 0.94 |
| `grep -E -c '[a-z]+_[0-9]+ = '` | 0.97 |
| `grep -E -o 'value_[0-9]+'` | 0.85 |
| `grep -E -c '.[0-9]{3} of'` | 0.90 |
| `sed 's/[0-9][0-9]*/N/g'` | 0.65 |
| `sed -E 's/(foo\|common) /X /'` | 0.98 |
| `sed -n '/value_9[0-9]/p'` | 0.96 |

### 2026-12-14：數百個 Agent 並發、無 Fork Pipeline 融合與 Daemon 架構量測

環境：macOS Apple Silicon，release 二進位檔大小 `1.3M`（`otool -L` 僅連結 `/usr/lib/libSystem.B.dylib`，零新增 crate、`libcurl` 僅於 `rush --daemon` 內 `dlopen` 載入）。

| 測試項目 | `rush` | `/bin/zsh` | 倍率 |
|---|---:|---:|---:|
| 冷啟動 `true`（N=50，平均 wall / CPU） | 9.59 ms / 3.55 ms | 16.89 ms / 4.22 ms | 1.76× wall / 1.19× CPU |
| 150 個並發 worker（`grep -rn \| head -5` + `shasum -a 256`）wall | 0.600 s | 1.099 s | **1.83×** |
| 150 個並發 worker（同上）總 CPU | 0.540 s | 1.980 s | **3.67×** |
| 30,000 行 `grep -rn \| head -5`（lazy DFS + 融合提早終止） | 31 ms | — | 立即 flush 終止 |

補充：
- `rush --daemon` 透過 `SOCK_DGRAM` + `kqueue(EVFILT_PROC, NOTE_EXIT)` 追蹤所有 `execve` 回退與外部命令，無額外 wrapper process。
- `gh` 讀取子集（`api`、`issue view/list --json`、`pr view/list/checks --json`、`pr diff`）透過 `rush --daemon` 內常駐 `dlopen` `libcurl` HTTP/2 連線池執行，免除每次 54.4 ms Go binary 啟動成本。

### 2026-12-14：CLI 整合實測（`git` 讀寫、`jq`、`gcloud`）

量測日期：2026-12-14（`rush` release 二進位檔大小 `2.2M`，`otool -L` 僅連結 `/usr/lib/libSystem.B.dylib`）。以 Python `time.perf_counter()` 與 `resource.getrusage(RUSAGE_CHILDREN)` 在暫存 repo（250 個檔案、2 次以上 commit、1 個已修改檔案）與隔離 `CLOUDSDK_CONFIG` 下輪流執行各 20 次（預熱 1 次），比較系統原生工具（`/usr/bin/git`、`/usr/bin/jq`、`/opt/homebrew/share/google-cloud-sdk/bin/gcloud`）與 `rush -c`（開啟 `RUSH_TOOL_STRICT=1` 確認全數於 rush 內執行，無回退）的中位數 wall / CPU 時間（ms）：

| 指令 | 系統工具（wall / CPU） | `rush -c`（wall / CPU） | 倍率（wall / CPU） |
|---|---:|---:|---:|
| `git rev-parse HEAD` | 615.55 ms / 15.12 ms | 107.97 ms / 5.58 ms | **5.70× / 2.71×** |
| `git status --short` | 52.31 ms / 17.39 ms | 24.76 ms / 8.47 ms | **2.11× / 2.05×** |
| `git log --oneline -20` | 282.48 ms / 16.15 ms | 49.70 ms / 5.47 ms | **5.68× / 2.95×** |
| `git diff --stat` | 119.62 ms / 16.53 ms | 33.42 ms / 5.66 ms | **3.58× / 2.92×** |
| `git add && git commit` | 187.40 ms / 50.99 ms | 26.83 ms / 7.86 ms | **6.98× / 6.49×** |
| `jq -r '.items[0].name'` | 7.89 ms / 2.63 ms | 9.97 ms / 2.89 ms | 0.79× / 0.91× |
| `gcloud config get-value core/project` | 1130.06 ms / 388.82 ms | 67.86 ms / 3.87 ms | **16.65× / 100.52×** |

註記：
- `git` 讀寫子集（`src/git/`，含動態 `dlopen` `libz.1.dylib`）與 `gcloud config`（`src/gcloud.rs`）免除外部程式與 Python runtime 啟動，`gcloud config get-value` CPU 時間由 `388.82 ms` 降至 `3.87 ms`（**100.52×**），`git add && git commit` CPU 由 `50.99 ms` 降至 `7.86 ms`（**6.49×**）。
- 單次冷啟動 `rush -c "jq ..."` 對 70 B 短 JSON 與 `/usr/bin/jq` 同為單一程序啟動，CPU 相當（2.89 ms 對 2.63 ms）；主要節省來自迴圈、多段 pipeline 及 `gh --json ... --jq ...` 不再額外 fork `jq` 子程序。

### 2026-12-14：全路線圖工具與語法實測（`awk`、`xargs`、`jq` pipeline、`diff`/`du`/`df`、zsh 語法）

量測日期：2026-12-14（`rush` release 二進位檔大小 `2.5M`，`otool -L` 僅連結 `/usr/lib/libSystem.B.dylib`）。以 Python `time.perf_counter()` 與 `resource.getrusage(RUSAGE_CHILDREN)` 在 `LC_ALL=C`、`PATH=/usr/bin:/bin` 下輪流執行各 20 次（預熱 1 次並驗證 stdout/exit code 一致），比較 `/bin/zsh -f -c`（不含 snapshot 載入成本）與 `rush`（開啟 `RUSH_TOOL_STRICT=1`）的中位數 wall / CPU 時間（ms）：

| 指令 | `/bin/zsh -f -c`（wall / CPU） | `rush`（wall / CPU） | 倍率（wall / CPU） |
|---|---:|---:|---:|
| `cat big.txt \| awk '{print $2}' \| head -20`（5,000 行） | 13.56 ms / 10.05 ms | 7.02 ms / 2.97 ms | **1.93× / 3.38×** |
| `printf 'f1.txt\nf2.txt\n' \| xargs wc -l` | 13.91 ms / 6.91 ms | 7.26 ms / 3.35 ms | **1.92× / 2.06×** |
| `cat items.json \| jq -r '.items[].name' \| head -5`（200 筆） | 12.69 ms / 8.91 ms | 8.10 ms / 3.85 ms | **1.57× / 2.32×** |
| `diff -u f1.txt f2.txt`（500 行，2 處修改） | 9.81 ms / 3.90 ms | 6.60 ms / 2.43 ms | **1.48× / 1.61×** |
| `du -sk tree`（200 檔案） | 11.55 ms / 4.50 ms | 7.84 ms / 3.03 ms | **1.47× / 1.48×** |
| `df -k /tmp` | 10.26 ms / 3.94 ms | 7.06 ms / 2.54 ms | **1.45× / 1.55×** |
| `s=HelloWorld; echo ${s:l} ${s:u} ${s/World/Rush}`（003a） | 6.68 ms / 2.64 ms | 6.13 ms / 2.41 ms | **1.09× / 1.10×** |
| `echo {1..20}`（003a） | 6.37 ms / 2.55 ms | 6.24 ms / 2.38 ms | **1.02× / 1.07×** |
| `cmd=echo; $cmd hello`（003b） | 6.42 ms / 2.44 ms | 6.05 ms / 2.28 ms | **1.06× / 1.07×** |

註記：
- 上表對照組為裸 `/bin/zsh -f`（無 snapshot）；在實際 Claude Code agent 路徑上（zsh + snapshot 約 13–16 ms CPU），避免回退至 zsh 額外省下約 10–14 ms CPU。
- `jq` 在 pipeline 中（`cat items.json | jq -r ... | head -5`）由單次冷啟動的 0.91× 提升至 **2.32× CPU**（8.91 ms → 3.85 ms）。
- `pgrep` 在 macOS Seatbelt 沙盒內系統 `/usr/bin/pgrep` 會因 `sysmond` 受限報錯（exit 3），而 `rush` 原生 `pgrep`（`sysctl KERN_PROC_ALL`）可正常回傳結果（exit 0）。

## Google CLI 022

[最新相容性檢查](docs/issues/022k-verification.md#最後一輪建置與回歸) 包含 473 種指令形式、307 組 API 邊界情境及 4 組慢速限流。合計兩種語系 1,568 次原版對照和 15,680 次額外 shell 路徑檢查，無差異或跳過。兩套錯誤情境分開驗收，不納入計時。每一批次的 CSV 都可以用 `python3 -B scripts/google-cli-parity.py --suite <批次> --report <檔案>` 在離線環境驗證並重算比值。

### 五個 CLI 同版複測

2026-12-16，macOS 27.2.1 arm64，Rust 1.99.1，Rush release `cc7886a`。使用 gcloud 594.0.1、gsutil 5.38、gws 0.22.5、kubectl v1.36.6-dispatcher（內含 Kustomize 5.8.1）和 kustomize 5.8.3。[完整 460 筆 CSV](docs/benchmarks/google-cli-022-release.csv) 涵蓋下列五批成功形式，原本各批的測量保留於後文。

- 每一種命令先在 C、en_US.UTF-8 各比對一次。460 種成功形式再各交錯量測 20 對。加上 13 種預期失敗的雙語系比對，共 10,146 對輸出與退出碼相符。四路並行每個 worker 各執行 3 次，兩端各 5,520 次另行核對，沒有跳過。
- 使用本機 API、合成資料和測試身分。原版 gsutil 測試端點使用 HTTPS，Rush 的測試端點使用 HTTP，kubectl 兩端皆為 HTTPS。用戶端 CPU 包括已結束的子程序。常駐 daemon CPU 另計，模擬 API 的 CPU 未納入。這些結果不包含真實網路延遲、OAuth 登入與實際資料量的影響。
- 先算每種命令的原版時間除以 Rush 時間，再按工具取中位數。吞吐量使用 Rush 除以原版。每種命令的權重相同，沒有依實際使用量加權。

| CLI | 成功形式 | 耗時 P50 | 耗時 P95 | CPU P50 | CPU P95 | 四路吞吐量 |
|---|---:|---:|---:|---:|---:|---:|
| `gcloud` | 190 | 36.95× | 32.28× | 104.24× | 94.85× | 35.86× |
| `gsutil` | 43 | 56.90× | 49.90× | 181.13× | 172.01× | 49.70× |
| `gws` | 57 | 19.90× | 17.84× | 56.08× | 53.81× | 19.91× |
| `kubectl` | 161 | 2.94× | 2.68× | 15.59× | 15.39× | 2.46× |
| `kustomize` | 9 | 1.81× | 1.95× | 3.94× | 3.90× | 1.77× |

以下時間均為 P50 / P95 毫秒。daemon 平均 CPU 取 `ps` 增量除以 20，解析度為 10 ms，0.00 表示可能低於取樣精度。daemon RSS 取樣最高 15.53 MiB。最後兩欄分別為原版 / Rush 的用戶端峰值 RSS 和每秒呼叫數。

| 形式 | 原版耗時 | Rush 耗時 | 原版 CPU | Rush CPU | daemon 平均 CPU | RSS MiB | 吞吐量 |
|---|---:|---:|---:|---:|---:|---:|---:|
| `gcloud config get-value project` | 272.45/286.40 | 7.67/8.62 | 193.27/204.77 | 2.32/2.81 | 0.50 | 67.61 / 3.14 | 12.4 / 460.0 |
| `gcloud run services list --format=json` | 365.74/374.13 | 7.31/11.30 | 293.52/300.78 | 2.34/2.83 | 0.00 | 95.73 / 3.16 | 8.7 / 323.2 |
| `gsutil ls gs://example-bucket/` | 489.36/500.96 | 7.98/9.63 | 421.24/429.51 | 2.27/2.53 | 0.00 | 68.72 / 3.19 | 6.4 / 314.0 |
| `gsutil stat gs://example-bucket/example.txt` | 495.85/525.39 | 8.32/9.53 | 427.60/460.01 | 2.41/2.54 | 0.00 | 68.25 / 3.19 | 6.0 / 342.9 |
| `gws drive files list --params …` | 161.08/163.44 | 7.94/8.42 | 120.79/123.23 | 2.12/2.29 | 0.50 | 42.31 / 3.28 | 15.9 / 426.0 |
| `gws sheets spreadsheets values get --params …` | 161.50/167.13 | 8.22/9.05 | 121.48/125.20 | 2.14/2.36 | 0.50 | 42.31 / 3.22 | 16.8 / 299.3 |
| `kubectl config current-context` | 23.90/26.25 | 6.89/8.30 | 26.84/29.19 | 2.09/2.54 | 0.00 | 44.27 / 3.17 | 131.1 / 260.6 |
| `kubectl get pods -n default -o json` | 28.38/30.76 | 9.49/10.92 | 33.70/36.17 | 2.14/2.33 | 0.50 | 46.80 / 3.17 | 114.7 / 252.4 |
| `kubectl kustomize core-gke` | 27.07/28.96 | 6.56/9.51 | 33.53/35.35 | 2.35/2.44 | 0.50 | 46.61 / 3.39 | 117.2 / 310.4 |
| `kustomize build core-gke` | 12.57/14.64 | 5.98/7.36 | 9.04/9.53 | 2.35/2.47 | 0.00 | 21.61 / 3.34 | 242.7 / 385.5 |

### 並行複測

460 種命令的耗時與用戶端 CPU 在 P50、P95 都降低。四路並行的初次樣本中，459 種吞吐量較高。唯一例外是 `kustomize build tests/fixtures/google/generator-binary`，原版為每秒 255.1 次，Rush 為 185.0 次。

[加長的 10 筆渲染量測](docs/benchmarks/google-cli-022-release-render.csv) 沿用同一個執行檔，對全部五組渲染 fixture 的兩個入口各量測 100 對。四個 worker 每個各跑 50 次，每端每種共 200 次。上述案例變成原版每秒 272.1 次、Rush 415.4 次。這輪十種吞吐量均高於原版，1,020 對比對及每端 2,000 次並行結果都相符。兩輪樣本數不同，沒有用後一輪取代原始數據。

### 同版啟動與程序次數

與原始版 `ff4e3f8` 使用相同建置設定。執行檔由 2,723,744 增至 3,402,432 bytes，增加 678,688 bytes（24.92%）。`cargo tree --depth 1` 僅有 `libc 0.2.191`，`otool -L` 只列 libSystem。網路傳輸由 daemon 動態載入系統 libcurl。

完整計時前後各一次。兩個 release 各暖機 2 次，再各交錯執行 200 次。兩輪一般 `true` 的用戶端 CPU P50 均增加 0.02 ms，耗時 P50 差異在 0.1 ms 內。

| 指令和輪次 | 原始版耗時 | 新版耗時 | 原始版 CPU | 新版 CPU | 原始版 / 新版 RSS MiB |
|---|---:|---:|---:|---:|---:|
| `true` 前 | 7.10/8.25 | 7.07/8.60 | 2.08/2.44 | 2.10/2.58 | 2.89 / 2.91 |
| `true` 後 | 6.96/8.39 | 6.89/8.12 | 2.05/2.40 | 2.07/2.38 | 2.89 / 2.91 |
| `gcloud config get-value project` 前 | 7.94/9.65 | 7.98/10.01 | 2.29/2.72 | 2.33/2.79 | 2.97 / 3.16 |
| `gcloud config get-value project` 後 | 7.08/8.62 | 7.04/8.74 | 2.09/2.52 | 2.12/2.60 | 2.97 / 3.16 |

每輪使用 200 個合成帳戶，依序檢查 daemon 首次取證、相同帳戶快取命中及強制外部執行。兩輪均以替身記錄實際啟動次數。呼叫端直接提供測試 token 時不啟動輔助程式。

| 路徑 | 前輪耗時 | 後輪耗時 | 前輪 CPU | 後輪 CPU | 每輪外部啟動 |
|---|---:|---:|---:|---:|---:|
| 冷快取取證 | 21.53/26.02 | 20.95/26.23 | 2.88/3.55 | 2.82/3.23 | 200 |
| 熱快取命中 | 8.54/10.71 | 8.14/10.14 | 2.87/3.51 | 2.78/3.18 | 0 |
| `RUSH_EXTERNAL=1` | 19.88/26.21 | 19.05/23.90 | 6.09/7.42 | 5.93/6.94 | 200 |

### 最初 317 種形式

2026-12-16，macOS 27.2.1 arm64，Rust 1.99.1，release 程式碼 `b0de79e`。上游為 gcloud 594.0.1、gsutil 5.38、gws 0.22.5、kubectl v1.36.6-dispatcher（Kustomize 5.8.1）與 kustomize 5.8.3。詳見 [022 驗收](docs/issues/022k-verification.md)、[原版差分腳本](scripts/google-cli-parity.py)與 [307 個成功案例的完整 CSV](docs/benchmarks/google-cli-022.csv)。

### 樣本與解讀方式

- 317 種形式先在 C 和 en_US.UTF-8 下各比對一次。307 種成功形式再用 C 交替執行 20 對，10 種預期錯誤只驗收輸出和狀態。合計 6,774 對，stdout、stderr、exit code 全部相符，未跳過任何形式。另以 4 個 worker 每端各跑 12 次，逐次核對輸出。
- 以暫存 HOME、假身分、本機 Discovery 檔、迴路 API、測試 CA 和 GKE 外掛替身隔離實際帳戶。Rush 使用空 PATH 及 `RUSH_TOOL_STRICT=1`，不會啟動原版 CLI。唯有 GKE 外掛案例須啟動指定的輔助程式。原版 gsutil 的模擬端點用 HTTPS，Rush 的 Storage 測試端點用 HTTP，Kubernetes 兩端均用 HTTPS。一般網路延遲、OAuth 更新與真實資料規模會改變結果。
- 各形式的 CPU 與 wall time 中位數均下降。下表先對每種形式計算原版 P50 除以 Rush P50，再取同一工具的中位數。吞吐量為 Rush 除以原版。每種形式權重相同，未依實際用量加權。執行期間共用主機負載有波動，保留所有樣本。

| CLI | 成功形式 | wall time 比值 | 用戶端 CPU 比值 | 四路並行吞吐量比值 |
|---|---:|---:|---:|---:|
| `gcloud` | 145 | 41.54× | 112.86× | 35.16× |
| `gsutil` | 43 | 56.78× | 179.59× | 52.03× |
| `gws` | 57 | 18.76× | 54.73× | 19.41× |
| `kubectl` | 58 | 2.85× | 14.22× | 2.32× |
| `kustomize` | 4 | 1.85× | 4.15× | 1.39× |

### 代表性命令

時間為 **P50 / P95 毫秒**。CPU 用 `getrusage` 計算用戶端與其已結束的子程序。獨立列出常駐 daemon 的整批 `ps` CPU 增量除以 20，解析度為 10 毫秒，0.00 可能低於量測精度。模擬伺服器的 CPU 未計入。daemon 的 RSS 取樣最高為 13.84 MiB。最後兩欄依原版 / Rush 排列，用戶端最大 RSS 由另一次 `/usr/bin/time -l` 取得，吞吐量單位為每秒呼叫次數。完整引數和 fixture 相對路徑可查 CSV。

| 形式 | 原版 wall | Rush wall | 原版 CPU | Rush CPU | daemon 平均 CPU | RSS MiB | 吞吐量 |
|---|---:|---:|---:|---:|---:|---:|---:|
| `gcloud config get-value project` | 301.26/422.08 | 7.02/21.98 | 231.66/265.62 | 2.93/3.88 | 0.50 | 67.62 / 3.09 | 9.0 / 185.3 |
| `gcloud container clusters list --format=json` | 380.28/411.83 | 8.84/11.19 | 301.54/329.81 | 2.41/2.79 | 0.00 | 108.23 / 3.14 | 6.8 / 315.2 |
| `gcloud run services list --format=json` | 504.15/592.59 | 15.02/23.93 | 383.08/426.13 | 3.25/3.82 | 0.50 | 98.30 / 3.14 | 5.0 / 170.3 |
| `gcloud projects list` | 327.97/437.31 | 8.90/36.45 | 241.91/255.99 | 2.76/3.13 | 0.50 | 74.11 / 3.28 | 9.1 / 203.9 |
| `gsutil ls gs://example-bucket/` | 497.12/519.86 | 8.33/10.75 | 425.82/445.88 | 2.39/2.69 | 0.00 | 68.20 / 3.14 | 6.4 / 292.9 |
| `gsutil stat gs://example-bucket/example.txt` | 569.15/702.57 | 8.58/14.57 | 491.47/599.64 | 2.63/3.41 | 0.50 | 68.20 / 3.14 | 6.3 / 352.8 |
| `gsutil cat gs://example-bucket/example.txt` | 498.59/526.41 | 9.10/11.75 | 429.08/449.81 | 2.43/3.06 | 0.50 | 68.83 / 3.17 | 6.4 / 261.0 |
| `gws drive files list --params …` | 160.84/165.03 | 8.45/9.22 | 120.98/122.89 | 2.18/2.50 | 0.50 | 42.28 / 3.17 | 16.0 / 351.0 |
| `gws sheets spreadsheets values get --params …` | 161.06/167.26 | 8.21/11.41 | 120.71/122.67 | 2.16/2.37 | 0.50 | 42.23 / 3.14 | 16.1 / 281.9 |
| `gws schema drive.files.list` | 89.21/93.34 | 7.61/10.41 | 78.04/80.91 | 2.09/2.34 | 0.00 | 42.27 / 3.16 | 36.4 / 449.3 |
| `kubectl config current-context` | 26.93/32.19 | 6.11/9.61 | 30.93/34.86 | 2.39/4.58 | 0.00 | 44.77 / 3.09 | 118.1 / 360.9 |
| `kubectl get pods -n default -o json` | 33.44/35.41 | 10.60/13.96 | 39.71/42.92 | 2.83/3.37 | 1.00 | 46.72 / 3.16 | 108.7 / 228.1 |
| `kubectl --kubeconfig=kube-plugin get pods -o json` | 44.75/48.13 | 23.44/26.15 | 43.06/45.75 | 5.25/5.57 | 1.00 | 47.44 / 3.34 | 73.4 / 153.2 |
| `kubectl logs demo` | 29.46/31.46 | 10.68/13.05 | 34.51/36.10 | 2.13/2.31 | 1.00 | 46.66 / 3.14 | 97.4 / 248.6 |
| `kustomize build core-gke` | 13.77/15.60 | 7.73/8.36 | 9.00/9.84 | 2.27/2.54 | 0.00 | 22.11 / 3.30 | 235.1 / 356.5 |
| `kubectl kustomize core-gke` | 26.27/27.28 | 7.87/9.58 | 32.34/33.33 | 2.27/2.56 | 0.00 | 46.30 / 3.33 | 117.8 / 322.1 |

### Kustomize 加長複測

主量測中，`components` 的四路吞吐量為原版每秒 236.3 次、Rush 175.3 次。另有 `patches` 的 wall time P95 分別為 35.97 ms 和 35.99 ms。共用主機負載波動，四種本機 fixture 再各測 100 對，每端 4 個 worker 各執行 50 次。第二輪兩項差異都未重現，408 對及並行輸出全部相符。原始數值保留在主 CSV，另附[加長複測的完整數據](docs/benchmarks/google-cli-022-kustomize.csv)。

| 範例 | 原版 wall P50 / P95 ms | Rush wall P50 / P95 ms | 每秒呼叫原版 / Rush |
|---|---:|---:|---:|
| core-gke | 13.60/16.25 | 7.77/9.37 | 277.8 / 470.3 |
| patches | 21.61/23.40 | 7.56/9.85 | 151.5 / 542.9 |
| generators | 13.28/15.86 | 7.40/10.80 | 261.8 / 409.1 |
| components | 14.07/16.82 | 7.56/9.53 | 249.0 / 529.7 |

### 啟動成本和輔助程序

同一台機器與建置設定，`ff4e3f8` 為 2,723,744 bytes，`b0de79e` 為 3,203,968 bytes，增加 480,224 bytes（17.63%）。兩版 Rust 直接相依都只有 `libc`，`otool -L` 在新版只列出 libSystem。網路請求使用 daemon 動態載入的系統 libcurl。

以兩個 release 交錯執行，各先暖機 2 次，再各 200 次。主量測前後各跑一輪。第一輪設定讀取期間延遲波動較大，兩次結果一併列出。

| 指令和輪次 | 基準 wall | 新版 wall | 基準 CPU | 新版 CPU | 基準 / 新版 RSS MiB |
|---|---:|---:|---:|---:|---:|
| `true` 前 | 6.72/9.51 | 6.61/8.94 | 2.16/2.58 | 2.17/2.67 | 2.89 / 2.88 |
| `true` 後 | 7.43/9.25 | 7.22/8.86 | 2.10/2.40 | 2.14/2.41 | 2.89 / 2.88 |
| `gcloud config get-value project` 前 | 10.93/196.58 | 11.07/128.50 | 3.29/5.34 | 3.56/5.46 | 2.97 / 3.11 |
| `gcloud config get-value project` 後 | 7.60/9.63 | 7.40/9.41 | 2.13/2.43 | 2.16/2.49 | 2.97 / 3.11 |

第二輪以 200 個合成帳戶交替做一次冷取證和一次快取命中。只計算替身實際記錄的目標程序。daemon 取證輔助程式的 CPU 不在用戶端 CPU 內。另一次行程內提供 token 的呼叫沒有啟動替身。8 個並行請求共用一個未快取的 SDK profile 時只取證一次，見 [022h](docs/issues/022h-credentials.md)。

| 路徑 | wall P50 / P95 ms | 用戶端 CPU P50 / P95 ms | 200 次內啟動替身 |
|---|---:|---:|---:|
| `gcloud auth print-access-token` 冷快取 | 21.87/28.57 | 2.86/3.30 | 200 次取證 |
| 同帳戶快取命中 | 8.62/11.21 | 2.83/3.36 | 0 |
| `RUSH_EXTERNAL=1 gcloud projects list --format=json` | 20.34/24.45 | 6.04/7.09 | 200 次外部指令 |

### Kubernetes 進階唯讀操作

`36a8d01` 的 [42 筆量測](docs/benchmarks/google-cli-022-kubernetes.csv) 與前述 317 種形式分開記錄。42 種成功操作各交替量測 20 對，另有 3 種條件未達成的 `wait`。含雙語系比對共 930 對，0 差異、0 跳過。全套 362 種形式另通過 724 次直接比對和 7,240 次 shell 檢查。

同樣使用本機 HTTPS 測試叢集與暫存 CA。依各命令的 P50 比值取中位數，原版 wall time 為 Rush 的 2.88 倍，用戶端 CPU 為 14.30 倍。四路吞吐量為原版的 2.34 倍。daemon RSS 取樣最高為 14.86 MiB。每欄單位與前表相同。原版和 Rush 的 discovery 請求次數、快取策略與 API 回應格式可能不同，遠端叢集的結果需另外量測。

| 形式 | 原版 wall | Rush wall | 原版 CPU | Rush CPU | daemon 平均 CPU | RSS MiB | 吞吐量 |
|---|---:|---:|---:|---:|---:|---:|---:|
| `kubectl api-resources` | 39.11/42.43 | 16.77/19.24 | 47.85/49.36 | 2.21/2.93 | 3.50 | 49.75 / 3.17 | 68.4 / 120.1 |
| `kubectl cluster-info` | 30.90/32.82 | 10.44/10.99 | 35.12/36.78 | 2.50/2.66 | 0.50 | 46.44 / 3.14 | 103.8 / 273.0 |
| `kubectl top pods --sum` | 29.33/30.41 | 9.75/13.94 | 29.13/32.72 | 2.17/2.34 | 1.00 | 47.02 / 3.17 | 104.5 / 279.3 |
| `kubectl top nodes` | 30.83/33.61 | 10.55/12.16 | 30.28/33.36 | 2.20/2.32 | 1.00 | 47.38 / 3.16 | 99.3 / 247.6 |
| `kubectl describe configmap demo` | 30.73/33.74 | 10.49/12.43 | 35.20/36.43 | 2.14/2.22 | 1.00 | 47.52 / 3.16 | 99.8 / 233.5 |
| `kubectl wait --for=condition=ready pod/demo --timeout=0s` | 32.02/33.01 | 11.48/11.96 | 34.29/35.87 | 2.51/2.69 | 1.00 | 45.92 / 3.17 | 95.7 / 223.4 |

此版 release 為 3,319,744 bytes，比 `ff4e3f8` 增加 596,000 bytes（21.88%），仍只直接相依 libc 且僅連結 libSystem。另重跑各 200 次啟動與替身取證。

| 指令 | 基準 wall | 新版 wall | 基準 CPU | 新版 CPU | 基準 / 新版 RSS MiB |
|---|---:|---:|---:|---:|---:|
| `true` | 7.51/9.24 | 7.14/9.13 | 2.07/2.33 | 2.09/2.30 | 2.89 / 2.89 |
| `gcloud config get-value project` | 7.55/9.48 | 7.23/9.17 | 2.11/2.49 | 2.15/2.45 | 2.97 / 3.11 |

| 路徑 | wall P50 / P95 ms | 用戶端 CPU P50 / P95 ms | 200 次內啟動替身 |
|---|---:|---:|---:|
| SDK 冷取證 | 21.87/25.87 | 2.88/3.42 | 200 |
| 同帳戶快取命中 | 8.55/11.55 | 2.83/3.49 | 0 |
| 強制外部執行 | 20.04/24.91 | 6.05/7.43 | 200 |

### Kustomize 多行文件與產生器

[五組 fixture 和兩個入口的量測](docs/benchmarks/google-cli-022-render.csv) 在 macOS arm64 release `49d647e` 執行。每種形式交替執行 100 對，另比對兩種語系，共 1,020 對無差異。4 個 worker 各執行 50 次，每個入口的原版及 Rush 每個 fixture 各 200 次，並行結果一致。本機渲染沒有 RPC 或外部取證。二進位檔為 3,352,816 bytes，較初始的 `ff4e3f8` 增加 23.10%。

以下耗時及 CPU 依序列出 P50 / P95 毫秒，RSS（MiB）與每秒呼叫次數為原版 / Rush。各形式用戶端 CPU P50 比值的中位數，`kustomize build` 為 3.92 倍，`kubectl kustomize` 為 14.29 倍。

| 形式 | 原版 wall | Rush wall | 原版 CPU | Rush CPU | RSS MiB | 吞吐量 |
|---|---:|---:|---:|---:|---:|---:|
| `kustomize build literal-blocks` | 13.41/16.19 | 7.62/9.65 | 8.75/9.34 | 2.24/2.52 | 21.83 / 3.34 | 278.3 / 447.3 |
| `kustomize build generator-binary` | 13.41/15.49 | 7.68/10.33 | 8.92/9.66 | 2.36/2.62 | 22.25 / 3.44 | 255.5 / 513.0 |
| `kustomize build generator-merge` | 13.52/18.68 | 7.37/9.40 | 9.26/10.34 | 2.27/2.53 | 22.89 / 3.47 | 258.0 / 424.6 |
| `kustomize build generator-replace` | 14.07/17.56 | 7.67/9.29 | 9.36/10.26 | 2.35/2.80 | 22.38 / 3.45 | 257.9 / 544.1 |
| `kustomize build generator-options` | 13.47/15.13 | 7.65/9.38 | 8.85/9.49 | 2.26/2.68 | 21.95 / 3.36 | 260.0 / 532.4 |
| `kubectl kustomize literal-blocks` | 27.70/29.81 | 8.35/10.72 | 32.65/34.16 | 2.42/2.73 | 45.50 / 3.36 | 119.4 / 452.1 |
| `kubectl kustomize generator-binary` | 27.96/31.14 | 8.42/10.53 | 33.04/35.05 | 2.50/2.82 | 46.09 / 3.44 | 116.9 / 478.1 |
| `kubectl kustomize generator-merge` | 27.52/29.92 | 7.82/9.73 | 33.58/35.19 | 2.35/2.62 | 45.89 / 3.48 | 115.8 / 359.2 |
| `kubectl kustomize generator-replace` | 27.07/29.69 | 7.81/10.59 | 33.29/34.77 | 2.31/2.73 | 45.67 / 3.47 | 98.9 / 370.5 |
| `kubectl kustomize generator-options` | 26.40/28.58 | 7.75/10.12 | 32.22/34.00 | 2.22/2.46 | 46.06 / 3.36 | 120.6 / 385.0 |

### Cloud SDK 多筆清單

[45 種多筆清單的完整量測](docs/benchmarks/google-cli-022-cloud-rows.csv) 分成 `projects` 16 種、`compute` 14 種、`iam` 10 種及 `run` 5 種。兩種語系分別比對程式輸出、狀態及 HTTP 請求順序，包含端點、篩選、各頁大小與 pageToken。每種再交替量測 20 對，合計 990 對相符。並行每端 4 個 worker 各執行 3 次，逐次比對輸出。這批 release `e4e0e5b` 執行檔為 3,352,832 bytes。

按各形式的 P50 比值取中位數，原版 wall time 為 Rush 的 35.23 倍，用戶端 CPU 為 94.78 倍。四路吞吐量為原版的 33.91 倍。daemon RSS 取樣最高為 13.92 MiB。以下單位與代表性命令相同。

| 形式 | 原版 wall | Rush wall | 原版 CPU | Rush CPU | daemon 平均 CPU | RSS MiB | 吞吐量 |
|---|---:|---:|---:|---:|---:|---:|---:|
| `gcloud projects list '--format=value(projectId,name,projectNumber)' --limit=3 --sort-by=name,projectId` | 291.70/298.50 | 8.27/10.86 | 212.82/218.48 | 2.22/2.47 | 0.50 | 73.09 / 3.25 | 11.2 / 374.5 |
| `gcloud projects list '--format=value(projectId,name,projectNumber)' '--filter=projectId:c-*'` | 289.17/296.86 | 8.51/10.25 | 211.03/218.11 | 2.25/2.46 | 0.50 | 73.72 / 3.23 | 11.3 / 227.0 |
| `gcloud projects list '--format=value(projectId,name,projectNumber)' '--filter=name=Alpha AND labels.env=dev'` | 290.92/302.20 | 9.23/14.58 | 212.75/219.73 | 2.41/2.73 | 0.50 | 73.02 / 3.25 | 11.2 / 417.8 |
| `gcloud compute instances list '--format=value(name,status)' --sort-by=name --limit=1` | 366.98/381.99 | 9.29/10.69 | 288.52/293.52 | 2.34/2.47 | 0.50 | 105.59 / 3.31 | 8.6 / 254.0 |
| `gcloud compute instances list '--format=value(name,status)' --limit=1 --zones=us-central1-a` | 367.59/392.68 | 9.46/10.53 | 285.81/292.67 | 2.34/2.64 | 0.50 | 105.80 / 3.22 | 8.7 / 298.7 |
| `gcloud compute instances list '--format=value(name,status)' --filter=labels.env=DEV --limit=1` | 364.56/389.46 | 9.84/17.06 | 286.08/302.46 | 2.44/2.75 | 0.50 | 105.83 / 3.27 | 8.8 / 268.2 |
| `gcloud iam service-accounts list '--format=value(email,displayName)' --filter=disabled=true --limit=1` | 290.18/300.86 | 9.36/10.52 | 209.38/215.97 | 2.36/2.72 | 0.00 | 72.56 / 3.25 | 11.3 / 419.1 |
| `gcloud iam service-accounts list '--format=value(email,displayName)' --limit=2 --sort-by=email --filter=displayName=Two` | 286.80/293.97 | 7.95/9.81 | 208.24/215.15 | 2.24/2.39 | 0.00 | 72.53 / 3.27 | 11.3 / 367.4 |
| `gcloud run services list '--format=value(metadata.name,metadata.labels.env)' '--filter=metadata.name=aa OR metadata.name=bb' '--sort-by=~metadata.name'` | 375.31/390.03 | 9.27/11.25 | 297.30/304.29 | 2.36/2.65 | 0.50 | 95.75 / 3.34 | 8.1 / 306.8 |

### Kubernetes JSONPath

[56 種進階 JSONPath 量測](docs/benchmarks/google-cli-022-jsonpath.csv) 以三筆測試 Pod 模擬存在和缺少欄位、不同狀態、多個容器及帶有點號的標籤。兩種語系及每種各 20 對交錯計時共 1,232 對，無差異。每端四路並行各執行 12 次，輸出全部相符。這批 release `f1d8364` 執行檔為 3,369,360 bytes。

各形式的原版 / Rush P50 中位數比值為 wall time 2.85 倍、用戶端 CPU 14.85 倍。Rush 的吞吐量為原版的 2.33 倍。daemon RSS 取樣最高為 14.66 MiB。

| 形式 | 原版 wall | Rush wall | 原版 CPU | Rush CPU | daemon 平均 CPU | RSS MiB | 吞吐量 |
|---|---:|---:|---:|---:|---:|---:|---:|
| `kubectl get pods -o 'jsonpath={.items[-2:].metadata.name}'` | 28.46/29.94 | 9.56/10.65 | 32.50/35.80 | 2.16/2.35 | 1.00 | 46.56 / 3.19 | 112.3 / 275.0 |
| `kubectl get pods -o 'jsonpath={.items[*].metadata.labels.app\.kubernetes\.io/name}'` | 29.95/33.03 | 11.19/12.33 | 34.25/36.62 | 2.46/2.74 | 1.00 | 46.64 / 3.19 | 107.4 / 233.5 |
| `kubectl get pods -o 'jsonpath={.items[?(@.status.phase=="Running")].metadata.name}'` | 30.23/36.43 | 10.97/11.65 | 34.17/36.84 | 2.44/2.66 | 0.50 | 46.61 / 3.19 | 103.2 / 218.8 |
| `kubectl get pods -o 'jsonpath={range .items[?(@.status.phase=="Running")]}{.metadata.name}{"\t"}{.spec.nodeName}{"\n"}{end}'` | 29.47/31.41 | 11.11/12.05 | 32.31/35.82 | 2.47/2.61 | 0.50 | 47.20 / 3.19 | 105.8 / 225.5 |
| `kubectl get pod/api-0 -o 'jsonpath={.status.conditions[?(@.type=="Ready")].status}'` | 28.47/38.54 | 10.82/13.98 | 32.09/36.09 | 2.26/2.37 | 0.50 | 47.00 / 3.19 | 111.1 / 285.5 |
| `kubectl get pods -o 'jsonpath={.items[*].status.containerStatuses[?(@.restartCount>0)].restartCount}'` | 27.77/28.79 | 9.77/12.37 | 31.82/34.42 | 2.14/2.32 | 1.00 | 45.80 / 3.19 | 114.7 / 263.1 |
| `kubectl get pods -o 'jsonpath={.items[::2].metadata.name}'` | 28.54/30.29 | 9.48/11.29 | 32.89/35.56 | 2.13/2.48 | 1.00 | 47.03 / 3.19 | 112.6 / 281.5 |
| `kubectl get pods -o 'jsonpath={.items[0].metadata.annotations}'` | 28.05/29.38 | 9.66/13.73 | 32.01/35.31 | 2.15/2.38 | 1.00 | 47.11 / 3.19 | 115.8 / 274.8 |

### 重現

```sh
cargo build --release --locked
python3 -B scripts/google-cli-parity.py --suite all --require-all --samples 20 --parallel 4 --csv target/google-cli-release.csv
python3 -B scripts/google-cli-parity.py --report target/google-cli-release.csv
python3 -B scripts/google-cli-parity.py --suite render --report docs/benchmarks/google-cli-022-release-render.csv
python3 -B scripts/google-cli-parity.py --suite baseline --require-all --samples 20 --parallel 4 --csv target/google-cli.csv
python3 -B scripts/google-cli-parity.py --suite kubernetes --require-all --samples 20 --parallel 4 --csv target/google-cli-kubernetes.csv
python3 -B scripts/google-cli-parity.py --suite jsonpath --require-all --samples 20 --parallel 4 --csv target/google-cli-jsonpath.csv
python3 -B scripts/google-cli-parity.py --suite cloud --require-all --samples 20 --parallel 4 --csv target/google-cli-cloud-rows.csv
python3 -B scripts/google-cli-parity.py --suite render --require-all --samples 100 --parallel 4 --calls-per-worker 50 --csv target/google-cli-render.csv
python3 -B scripts/google-cli-parity.py --suite baseline --require-all --samples 100 --parallel 4 --calls-per-worker 50 --filter "kustomize build" --csv target/kustomize.csv
python3 -B scripts/google-cli-parity.py --startup-before /path/to/rush-at-ff4e3f8 --samples 200
```

CSV 需指定尚未存在的檔案。基準版需以相同 Rust 版本及 release 選項建置。兩個版本的設定讀取都是行程內操作。若要連同 alias、function、agent prefix 和重導向驗收，請另跑 [022k 的步驟](docs/issues/022k-verification.md)。
