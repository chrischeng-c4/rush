# 007 檔案與系統狀態工具

- 狀態：已完成（`src/fs_tools.rs` 7 工具 + `ps`/`lsof` 可行性實證，`tests/fs_tools_parity.rs`）
- 優先級：P2
- 依賴：004、008、010

## 問題

以下工具 rush 沒有在 process 內執行（2026-12-13，rush:console 的次數）：

| 工具 | 次數 | 性質 |
|---|---:|---|
| `rm` | 377 | 刪除 |
| `mv` | 182 | 移動，可能覆寫 |
| `chmod` | 153 | 改權限 |
| `diff` | 362 | 唯讀（另有 alias 的 8 筆，見 003） |
| `du` | 351 | 唯讀，需要讀目錄大小 |
| `df` | 251 | 唯讀，需要 `statfs` |
| `pgrep` | 604 | 唯讀，需要列出行程 |

`ps`（500）與 `lsof`（273）也在同一類，但見下面的「需要確認」。

**guard 的現況**（`src/guard.rs`）：只擋 `rm`、`rmdir`、`unlink` 在 Git root 之外，`find -delete`、`dd`、`sudo` 等。**`mv` 覆寫、`chmod`、`>` 覆寫檔案都不在 guard 內。** 所以在接手這些工具之前，要先決定 guard 要擋什麼。

## 範圍

1. **唯讀工具先做**：`diff`（只接手無選項或 `-u` 的檔案比對）、`du`（只接手 `du -sk <路徑>`）、`df`（只接手 `df -k`）、`pgrep`（只接手 `pgrep 名稱`，依 `/bin/ps` 的結果）。
2. **寫入工具後做**：`rm`、`mv`、`chmod`。
   - `rm` 接手時，guard 的 Git root 規則不變；接手的形式只限於單一檔案或空目錄。
   - `mv` 與 `chmod`：只接手不覆寫、目標明確的形式，覆寫或遞迴的形式交給外部程式。
3. **`ps` 與 `lsof`**：先確認在 macOS 上可行性。`ps` 是 setuid root，一般程序沒有權限看到所有行程；rush 內部執行時看到的行程範圍可能和 `/bin/ps` 不同。若不能證明相同，這兩者維持外部程式。這是回退（見[路線圖規則 9](../roadmap.md#4-每個內建命令與回退的規則)），不是最終狀態；`ps` 與 `lsof` 的最終處理由使用者決定（見路線圖第 7 節「其他待確認」）。

## 不在範圍

- `rm -r`、`rm -f` 以外的旗標、`mv -f`、`chmod -R`、`find -exec rm`：一律交給外部程式並仍過 guard。
- 任何需要 root 的操作。

## 驗收條件

- [ ] 不需要任何設定，且 agent 寫的命令不因此改變。
- [ ] 每個接手的形式，與系統程式比對 stdout、stderr、結束狀態，C 與 en_US.UTF-8，含錯誤情況（不存在、權限不足、目錄非空）。
- [ ] `tests/agent_guard.rs` 新增的案例：會刪除或覆寫的形式，在接手後仍被 guard 擋下或交給外部程式的 guard 檢查。
- [ ] 一個測試證明：`mv` 覆寫檔案與 `> 檔案` 覆寫的行為，在 guard 的決定寫入 README 之前不改變。
- [ ] `ps`、`lsof` 的結論：可行並有比對測試，或寫明維持外部程式與理由。
- [ ] 量測：唯讀工具的 CPU 差值寫入 BENCHMARKS.md。

## 風險

- 寫入工具出錯會造成資料遺失。接手的範圍要小，並先在 008 的試行中只接手唯讀工具。
- `pgrep` 與 `ps` 的結果依行程權限不同，測試結果在不同環境可能不同。
- `df` 與 `du` 的輸出格式依 locale 與區塊大小（`BLOCKSIZE`，已在 `ENV_NAMES`）而異。

## `ps` 與 `lsof` 可行性結論（維持外部程式）

2026-12-14 於本機 macOS（arm64）實測結果：

1. **`/bin/ps`（`-rwsr-xr-x 1 root wheel`）**：
   - `/bin/ps` 具備 **setuid-root** 位元，執行時以 `euid=0` 讀取其他使用者與 root 行程的完整引數列（`KERN_PROCARGS2`）、環境資訊、CPU/RSS 與終端機欄位。
   - 非特權的 `rush` 程序呼叫 `proc_pidinfo(pid, PROC_PIDTBSDINFO, ...)` 與 `proc_name(pid, ...)` 對 root 行程（如 PID 1 `launchd`）皆回傳 `0`（`EPERM`），無法取得其他使用者行程的完整 `KERN_PROCARGS2` / 狀態細節；即使透過 `sysctl(KERN_PROC_ALL)` 可見基本 `kinfo_proc` 欄位，在 `ps aux` / `ps -ef` 等常見旗標下仍無法保證與 `/bin/ps` 的行程可見範圍與欄位輸出一致。
   - **結論**：依路線圖規則 9，**維持外部程式回退**，不內建 `ps`。
2. **`/usr/sbin/lsof`（`-rwxr-xr-x 1 root wheel`）**：
   - `lsof` 透過 `libproc`（`PROC_PIDLISTFDS`、`PROC_PIDFDVNODEPATHINFO`、`PROC_PIDFDSOCKETINFO`、`PROC_PIDFDPIPEINFO` 等）走訪跨行程的檔案描述子、socket、vnode 與 mount 資訊。
   - 非特權程序只能枚舉自己 UID 的行程 FD，且對不同類型 FD（socket 狀態、IPv4/IPv6、Unix domain socket、kqueue、mach port、vnode path）有大量與 XNU 版本相依的格式邏輯，維護成本高且難以證明與系統 `/usr/sbin/lsof` 完全等價。
   - **結論**：**維持外部程式回退**，不內建 `lsof`。
3. **附註：`pgrep`**：
   - `/usr/bin/pgrep` 非 setuid（`-rwxr-xr-x`），在現代 macOS 上透過 `libsysmon.dylib`（`sysmond`）查詢行程名稱並以 `libc::regcomp`/`regexec` 比對 ERE。
   - `rush` 透過非特權 `sysctl(CTL_KERN, KERN_PROC, KERN_PROC_ALL)` 取得全系統行程表（含 PID 1 等 root 行程），對截斷的 16-byte `p_comm` 以 `proc_name` / `proc_pidpath` 補齊完整執行檔名稱，排除自身與所有祖先 PID，並使用相同的 `libc::regcomp(REG_EXTENDED)` 比對；僅接手已證明的精簡形式（`pgrep [-xqli] <pattern>`，單一 ASCII/C-locale pattern），其餘旗標（`-f`、`-n`、`-o`、`-u`、`-U`、`-G`、`-P`、`-v`、`-a`、多 pattern 等）皆透明回退 `/usr/bin/pgrep`。
