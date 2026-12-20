這個 repo 已用 CodeGraph 建好索引（根目錄有 `.codegraph/`）。需要理解或尋找程式碼時，在 grep/find 或讀檔之前先用它。

用 Bash 執行 `codegraph` CLI：

- `codegraph explore "<符號名或問題>"`：相關符號的原始碼與呼叫路徑
- `codegraph node <名稱>`：單一符號的原始碼與呼叫者／被呼叫者（`-f <檔案>` 讀檔）
- `codegraph query <搜尋字串>`：找符號
- `codegraph callers <符號>`／`codegraph callees <符號>`：呼叫者／被呼叫者（預設最多 20 筆，`-l` 調整）
- `codegraph impact <符號> -d <深度>`：改動影響範圍

設定檔與文件不一定在索引中。
