# rush 量測結果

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

2026-12-16，macOS arm64，Rust 1.99.1 release。第一批的 [原版差分腳本](scripts/google-cli-parity.py) 使用隔離 HOME、假 token、本機 Discovery 文件、迴路 API、測試 CA 和假 GKE 取證外掛。沒有連線到真實專案或叢集。上游版本見 [022](docs/issues/022-google-cli.md#基準與移植來源)。

```sh
cargo build --release --locked
python3 scripts/google-cli-parity.py --samples 20 --parallel 4
```

28 種形式每種先各跑一次 C 和 en_US.UTF-8，再以 C 交錯量測 20 次。共 616 組比對，stdout、stderr 與 exit code 全相同，未跳過任何形式。每項另以 4 個並行 client 執行 12 次，輸出也必須相符。Rush 端使用空 PATH 和 `RUSH_TOOL_STRICT=1`，原生形式未啟動目標 CLI。GKE 外掛案例會呼叫一次測試取證程式。另有 8 個並行 client 共用同一 gcloud 冷快取的測試，驗證只啟動一次取證。

時間欄均為 **P50 / P95 毫秒**。CPU 含 client 及其子程序，以 getrusage 量測。daemon CPU 為整批 ps 累積時間增量除以樣本數，解析度 10 毫秒，顯示 0.00 可能是低於量測精度。daemon 在本輪的 RSS 峰值取樣為 14.45 MiB。最後兩欄依原版 / Rush 列出，RSS 為另一次 `/usr/bin/time -l` 的最大常駐集，吞吐量單位為每秒完成呼叫。這些數字包含程序啟動與本機 API 模擬成本。gsutil 原版的模擬端點需要 HTTPS，Rush 的 Storage 測試端點是 HTTP。Kubernetes 兩端都用 HTTPS。請勿推算成真實 WAN 加速倍率。

| 形式 | 原版 wall | Rush wall | 原版 CPU | Rush CPU | daemon 平均 CPU | RSS MiB | 吞吐量 |
|---|---:|---:|---:|---:|---:|---:|---:|
| `gcloud config get-value project` | 282.77/304.13 | 7.17/8.19 | 211.24/231.70 | 2.29/2.55 | 0.50 | 69.03 / 3.06 | 11.5 / 400.9 |
| `gcloud projects list --format=json` | 326.82/478.15 | 7.00/13.83 | 253.84/381.19 | 2.45/3.92 | 0.50 | 73.53 / 3.11 | 9.7 / 315.5 |
| `gcloud projects describe example-project --format=json` | 311.38/354.40 | 8.92/10.32 | 231.52/270.94 | 2.46/2.94 | 0.50 | 73.42 / 3.11 | 10.8 / 344.3 |
| `gcloud run services list --format=json` | 405.19/440.14 | 8.56/11.77 | 325.20/350.65 | 2.46/3.77 | 0.50 | 97.03 / 3.11 | 8.0 / 296.8 |
| `gcloud run services list --region=us-central1 --format=json` | 408.52/428.96 | 8.88/11.61 | 330.30/347.96 | 2.47/2.80 | 0.50 | 96.11 / 3.11 | 7.9 / 272.6 |
| `gcloud run services describe demo --region=us-central1 --format=json` | 408.06/439.27 | 8.89/10.68 | 331.82/362.57 | 2.48/2.86 | 0.50 | 96.73 / 3.11 | 8.0 / 365.1 |
| `gcloud container clusters list --format=json` | 411.39/430.47 | 10.00/14.65 | 333.22/355.88 | 2.63/3.13 | 0.50 | 110.05 / 3.11 | 8.4 / 325.4 |
| `gcloud container clusters describe demo --zone=us-central1-a --format=json` | 390.37/423.96 | 9.62/11.51 | 315.46/346.69 | 2.55/3.06 | 0.50 | 108.14 / 3.11 | 7.3 / 276.1 |
| `gcloud storage ls gs://example-bucket/` | 399.87/436.94 | 8.58/10.63 | 312.70/337.03 | 2.43/2.85 | 0.50 | 84.05 / 3.14 | 7.9 / 295.5 |
| `gcloud storage objects describe gs://example-bucket/example.txt --format=json` | 410.44/460.52 | 9.32/17.67 | 320.76/364.46 | 2.43/3.07 | 0.50 | 83.77 / 3.14 | 7.5 / 367.1 |
| `gsutil ls gs://example-bucket/` | 555.44/633.55 | 8.45/11.42 | 494.12/556.12 | 2.59/2.94 | 0.50 | 68.23 / 3.11 | 5.6 / 252.6 |
| `gsutil stat gs://example-bucket/example.txt` | 538.20/673.50 | 8.51/11.63 | 470.60/599.60 | 2.42/2.75 | 0.50 | 68.19 / 3.11 | 6.1 / 409.4 |
| `kubectl config current-context` | 25.45/29.23 | 6.92/8.87 | 29.54/31.46 | 2.29/2.47 | 0.00 | 44.88 / 3.08 | 119.7 / 244.2 |
| `kubectl config get-contexts` | 26.19/36.05 | 7.94/11.11 | 29.38/33.53 | 2.52/3.11 | 0.00 | 44.02 / 3.06 | 118.7 / 199.5 |
| `kubectl get pods -n default -o json` | 30.96/32.74 | 11.29/12.69 | 30.40/33.54 | 2.50/2.71 | 1.00 | 47.06 / 3.12 | 107.3 / 228.9 |
| `kubectl get services -o json` | 29.75/31.67 | 10.27/13.10 | 31.79/34.66 | 2.45/2.85 | 1.00 | 46.17 / 3.12 | 94.4 / 300.3 |
| `kubectl get deployments -o json` | 28.28/29.54 | 10.39/12.55 | 29.38/33.03 | 2.22/2.47 | 1.00 | 45.06 / 3.12 | 116.2 / 283.4 |
| `kubectl get namespaces -o json` | 28.48/32.17 | 10.71/12.82 | 29.40/33.27 | 2.23/2.82 | 0.50 | 46.06 / 3.12 | 110.8 / 198.1 |
| `gws drive files list --params …` | 171.12/230.79 | 8.43/10.78 | 130.11/171.26 | 2.42/4.13 | 0.00 | 42.77 / 3.09 | 14.5 / 330.5 |
| `gws drive files get --params …` | 176.03/198.07 | 7.85/9.76 | 135.46/147.62 | 2.57/3.18 | 0.00 | 42.56 / 3.08 | 14.9 / 286.4 |
| `gws sheets spreadsheets get --params …` | 176.38/204.82 | 8.03/11.89 | 130.29/146.16 | 2.38/2.94 | 0.50 | 42.25 / 3.09 | 15.6 / 277.9 |
| `gws sheets spreadsheets values get --params …` | 168.18/182.27 | 9.16/10.49 | 127.42/134.10 | 2.29/2.92 | 0.50 | 42.41 / 3.09 | 14.4 / 419.4 |
| `gws gmail users messages list --params …` | 169.41/187.72 | 9.23/10.76 | 126.32/144.10 | 2.63/2.82 | 0.50 | 42.30 / 3.06 | 15.8 / 269.2 |
| `gws gmail users messages get --params …` | 164.16/183.92 | 8.28/12.02 | 125.11/136.21 | 2.24/2.38 | 0.00 | 42.28 / 3.08 | 16.7 / 348.8 |
| `gws calendar events list --params …` | 168.58/175.17 | 8.38/13.09 | 126.96/134.44 | 2.33/2.55 | 0.00 | 42.23 / 3.09 | 15.9 / 410.7 |
| `kubectl --kubeconfig=kube-plugin get pods -o json` | 42.94/47.21 | 24.11/28.16 | 36.59/44.68 | 5.39/5.86 | 1.00 | 46.33 / 3.30 | 80.4 / 145.8 |
| `kustomize build core-gke` | 12.31/14.61 | 6.11/10.49 | 8.84/10.04 | 2.28/2.64 | 0.00 | 21.78 / 3.25 | 220.7 / 501.7 |
| `kubectl kustomize core-gke` | 28.90/30.64 | 8.13/9.20 | 33.72/35.93 | 2.51/2.75 | 0.00 | 45.75 / 3.25 | 111.5 / 255.6 |
