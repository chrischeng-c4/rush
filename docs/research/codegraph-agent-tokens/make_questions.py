# 產生 questions.json。標準答案以 grep 加讀原始碼查證，沒有用 codegraph 的輸出。
import json

A = "crates/"
Q = []


def q(id, repo, type, prompt, answer):
    Q.append(dict(id=id, repo=repo, type=type, prompt=prompt, answer=answer))


FN = '每個元素寫成 "相對路徑::函式名"。'

q("r1", "rush", "定義", "哪個函式把直接呼叫 rm/rmdir/unlink 的目標移到垃圾桶（該工具的進入點）？哪個函式解析垃圾桶目錄的位置？列出這兩個函式。" + FN,
  ["src/fs_tools.rs::trash_rm", "src/guard.rs::trash_dir"])
q("r2", "rush", "呼叫者", "列出 src/ 中所有直接呼叫 `deny_unread` 的函式。" + FN,
  ["src/agent.rs::check_source", "src/agent.rs::run_direct_sh", "src/agent.rs::run", "src/agent.rs::check_dialect_source",
   "src/agent.rs::run_shim_claude_zsh", "src/agent.rs::run_shim", "src/guard.rs::nested", "src/guard.rs::deny_text"])
q("r3", "rush", "影響範圍", "要改 `trash_dir` 的回傳型別。列出受影響的呼叫鏈兩層：直接呼叫 `trash_dir` 的函式，以及直接呼叫那些函式的函式（只算 src/ 的非測試程式）。兩層放在同一個清單。" + FN,
  ["src/fs_tools.rs::trash_rm", "src/guard.rs::is_catastrophic_target", "src/awk_xargs.rs::exec_xargs_batch",
   "src/shell.rs::run_simple", "src/guard.rs::remove"])
q("r4", "rush", "流程", "rush-agent 收到 Claude Code 的 bash 工具 invocation。依序找出負責下列六步的函式（每步一個，取該步主要的那一個函式）："
  "(1) 把 invocation 字串拆成各部分 (2) 讀取並索引 shell snapshot (3) guard 檢查解析後的指令 (4) 判斷 rush 能否整條自己執行（src/agent.rs 的檢查器入口方法） "
  "(5) 由 rush 自己執行 (6) 不能執行時 exec 原本的 shell。" + FN,
  ["src/agent.rs::parse_invocation", "src/agent.rs::load_index", "src/guard.rs::check", "src/agent.rs::whole",
   "src/agent.rs::execute_rush_prog", "src/agent.rs::hand_over"])
q("r5", "rush", "設定值", "環境變數 `RUSH_GUARD_TRASH` 設成哪些值（去掉前後空白後）會停用垃圾桶轉向？列出全部，大小寫照原始碼。",
  ["0", "false", "FALSE", "no", "NO", "off", "OFF"])
q("r6", "rush", "shell 腳本", "scripts/e2e-claude.sh 讓 Claude 依序跑三個指令。三個指令預期走的 route 依序是什麼？第三個指令預期的結束狀態是多少？"
  '清單格式為 ["1:<route>","2:<route>","3:<route>","<狀態>"]。', ["1:rush", "2:zsh", "3:blocked", "126"])
q("r7", "rush", "CI 設定", "CI 的 macOS 測試 job 用哪個 runner image？它執行的測試指令是什麼？清單依序為 [image, 指令]。",
  ["macos-26", "cargo test --locked --no-fail-fast"])

q("a1", "ra", "定義", "名為 `prettify_macro_expansion` 的函式有哪些定義？全部列出。" + FN,
  [A + "syntax-bridge/src/prettify_macro_expansion.rs::prettify_macro_expansion",
   A + "hir-expand/src/prettify_macro_expansion_.rs::prettify_macro_expansion"])
q("a2", "ra", "呼叫者", "列出 crates/ 中所有直接呼叫 `skip_trivia_token` 的函式。" + FN,
  [A + p for p in [
      "hir-def/src/expr_store/lower.rs::comma_follows_token", "hir/src/semantics.rs::descend_node_into_attributes",
      "ide-assists/src/handlers/convert_closure_to_fn.rs::handle_call", "ide-assists/src/handlers/extract_variable.rs::extract_token_range_of",
      "ide-assists/src/handlers/toggle_macro_delimiter.rs::macro_semicolon", "ide-assists/src/handlers/wrap_unwrap_cfg_attr.rs::attempt_get_derive",
      "ide-completion/src/context/analysis.rs::analyze", "ide-completion/src/context/analysis.rs::classify_name_ref",
      "ide-diagnostics/src/handlers/unresolved_field.rs::add_field_to_struct_fix", "ide-diagnostics/src/handlers/unresolved_field.rs::record_field_layout",
      "ide/src/extend_selection.rs::extend_tokens_from_range", "ide/src/signature_help.rs::signature_help",
      "syntax/src/ast/prec.rs::next_token_of", "syntax/src/validation.rs::validate_trait_object_ty_plus",
      "syntax/src/validation.rs::validate_impl_object_ty_plus", "syntax/src/validation.rs::validate_const"]])
q("a3", "ra", "影響範圍", "要改 `convert_reference_type` 的簽名。列出受影響的呼叫鏈兩層：直接呼叫它的函式，以及直接呼叫那些函式的函式。兩層放在同一個清單。" + FN,
  [A + "ide-assists/src/handlers/generate_function.rs::maybe_displayed_type",
   A + "ide-assists/src/handlers/generate_getter_or_setter.rs::generate_getter_from_info",
   A + "ide-assists/src/handlers/generate_function.rs::fn_arg_type",
   A + "ide-assists/src/handlers/generate_getter_or_setter.rs::items"])
q("a4", "ra", "流程", "LSP 的 textDocument/definition 請求怎麼走到實作？依序找出：(1) 註冊這個 request handler 的函式 (2) 處理請求的 handler "
  "(3) ide crate 對外的 Analysis 方法 (4) ide crate 內真正做跳轉的函式。" + FN,
  [A + "rust-analyzer/src/main_loop.rs::on_request", A + "rust-analyzer/src/handlers/request.rs::handle_goto_definition",
   A + "ide/src/lib.rs::goto_definition", A + "ide/src/goto_definition.rs::goto_definition"])
q("a5", "ra", "呼叫者（同名）", "`ide` crate 有 `Analysis::find_all_refs` 方法，也有 `references::find_all_refs` 自由函式。"
  "只列出呼叫 `Analysis::find_all_refs` **方法**的非測試函式。" + FN,
  [A + "ide/src/references.rs::find_all_refs", A + "rust-analyzer/src/handlers/request.rs::handle_references",
   A + "rust-analyzer/src/handlers/request.rs::show_ref_command_link"])
q("a6", "ra", "字串／設定值", "rust-analyzer 執行檔在使用者沒設 `RA_LOG` 時用什麼 log filter？覆寫 log 檔路徑的環境變數是哪個？清單依序為 [filter, 變數名]。",
  ["warn", "RA_LOG_FILE"])
q("a7", "ra", "文件", "依使用手冊的 troubleshooting 文件：要看專案載入過程的詳細日誌應把 `RA_LOG` 設成什麼值？要完整擷取編輯器與伺服器之間的 LSP 訊息要執行哪個命令"
  '（不含 "rust-analyzer:" 前綴）？清單依序為 [值, 命令名]。', ["project_model=debug", "Toggle LSP Logs"])

SUFFIX = ('\n\n只讀取目前目錄中的程式碼庫，不要修改任何檔案。回答的最後一行必須是 `ANSWER: ` 加一個 JSON 字串陣列，'
          '之後不要再有文字。相對路徑以 repo 根目錄起算。')
json.dump(dict(suffix=SUFFIX, questions=Q), open("questions.json", "w"), ensure_ascii=False, indent=1)
