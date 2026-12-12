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

## 沒有量測的部分

- 真實終端機 app 上的畫面更新延遲（這裡只量到 pty 上 shell 回寫 bytes 的時間）。
- Linux。所有數字都來自 macOS（Darwin 27.2，Apple M1 Max）。
- 長時間執行的互動 session 的記憶體變化。
- 有 `~/.rushrc` 時的 rush 啟動時間；有補全與 plugin 的 zsh 在 pty 上的按鍵回應。
- 大型 script（上千行）的 parse 與執行時間。
- 透過 Claude Code 或 Codex 實際執行時的端到端差異（它們各自還有 hook 與包裝層）。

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
