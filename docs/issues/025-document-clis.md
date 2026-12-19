# 025 文件類 CLI：CSV 與 XLSX 讀取

**版本 1.0 · 2026-12-18**　GitHub [#66](https://github.com/chrischeng-c4/rush/issues/66)、[#67](https://github.com/chrischeng-c4/rush/issues/67) · [索引](README.md)

## 決定

2026-12-18 使用者決定擴增文件類 CLI 的覆蓋率，本輪規劃 CSV 與 XLSX 讀取。目前沒有使用量資料。之後需要取捨時，依使用量排序。PDF 不在本輪。

本文件是計畫，尚未實作。

## 對照的原版

選 [csvkit](https://github.com/wireservice/csvkit)。它同時涵蓋 CSV 命令和 XLSX 讀取（`in2csv`）。它以 Python 執行，原生化可省下直譯器啟動成本，實際差距要量測後才寫入。實作前固定版本。

## 順序與範圍

| 階段 | 議題 | 範圍 | 相依 |
|---|---|---|---|
| 1 | [#66](https://github.com/chrischeng-c4/rush/issues/66) | `csvcut`、`csvgrep`、`csvsort`、`csvlook`、`csvjson`、`csvstat` 的常用形式 | 無新相依 |
| 2 | [#67](https://github.com/chrischeng-c4/rush/issues/67) | `in2csv` 讀 XLSX | 系統 `libz` |

不含寫入或修改 XLSX。不支援的形式有原版就交回原版，沒有就報錯。

## 風險

- csvkit 會推斷型別（數字、布林、日期、空值）。`csvsort`、`csvjson`、`csvstat` 的輸出取決於推斷結果，是一致性最難的部分。
- `csvstat` 有浮點與排版格式，逐字比對做不到的項目要逐條列出，交使用者決定。
- XLSX 的日期與數字格式由樣式決定。
- XLSX 是 zip 加 XML。解壓大小、項目數和 XML 深度要有上限。

## 驗證

依 TDD，先寫與原版比對的測試。用合成資料，C 和 en_US.UTF-8 各一次，比較 stdout、stderr、exit code。原版裝在暫存目錄。效能依 [效能與互動設計原則](../performance.md) 量測。

## 後續

PDF 抽文字（`pdftotext`、`pdfinfo`）自行解析的工作量大，要先評估能否和原版輸出一致，再決定是否開議題。
