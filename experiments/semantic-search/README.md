# 語意搜尋實驗原型（#112）

不合併的原型，只用來量測；不屬於 rush 的 build。結果見
[`docs/research/local-semantic-search.md`](../../docs/research/local-semantic-search.md)。

測試對象固定：rush `82b2e67`，[helix](https://github.com/helix-editor/helix) `a05c151`（25.07.1）。
測試題在 `questions.jsonl`（由 `scripts/make_questions.py` 產生），在執行任何搜尋前 commit。

## 重跑

工作目錄放 `rush/`、`helix/`（固定 commit 的 clone）與 `models/e5`、`models/qwen`（版本見報告）。
需要 Python 3.12、torch 2.7.0、transformers 4.55.4、tree-sitter 0.25.2、tree-sitter-rust 0.24.0、numpy。

```
python scripts/check_questions.py <工作目錄>/rush <工作目錄>/helix
python scripts/evaluate.py <工作目錄>
python scripts/report.py <工作目錄>/results.jsonl
python scripts/posthoc.py <工作目錄>
```

`results.jsonl` 是報告所用的逐題名次。實驗在準確度步驟停止，所以沒有 Rust 原型。
