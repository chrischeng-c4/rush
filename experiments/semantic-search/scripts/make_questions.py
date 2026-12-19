"""測試題的原始資料。執行後寫出 questions.jsonl。任何搜尋執行前已定案。

每列：(類別, 語言, 題目, 正確答案, grep 查詢)。
類別 S=知道符號名，P=只知道用途。答案是 "路徑::函式"，任一個即算對。
grep 查詢是 agent 依題目依序嘗試的 ERE（不分大小寫），最多 3 次。
"""
import json
import pathlib

RUSH = [
 ("S","en","Where is `run_pipe_groups` defined?",["src/shell.rs::run_pipe_groups"],["fn run_pipe_groups","run_pipe_groups"]),
 ("S","zh","`resolve_cached_token` 的實作在哪裡？",["src/gh.rs::resolve_cached_token"],["fn resolve_cached_token","resolve_cached_token"]),
 ("S","en","Show me the code of `is_catastrophic_target`.",["src/guard.rs::is_catastrophic_target"],["fn is_catastrophic_target","is_catastrophic_target"]),
 ("S","zh","請找出 `load_index` 這個函式",["src/agent.rs::load_index"],["fn load_index","load_index"]),
 ("S","en","I need to modify `myers_diff`; where does it live?",["src/fs_tools.rs::myers_diff"],["fn myers_diff","myers_diff"]),
 ("S","zh","`acquire_gate` 寫在哪個檔案？",["src/ipc.rs::acquire_gate"],["fn acquire_gate","acquire_gate"]),
 ("S","en","Find the definition of `complete_git`.",["src/complete.rs::complete_git"],["fn complete_git\\b","complete_git"]),
 ("S","zh","我要看 `record_proc_exit` 的內容",["src/daemon.rs::record_proc_exit"],["fn record_proc_exit","record_proc_exit"]),
 ("S","en","Where is `set_env_prefix` implemented?",["src/rollout.rs::set_env_prefix"],["fn set_env_prefix","set_env_prefix"]),
 ("S","zh","`slice_word` 定義在何處？",["src/expand.rs::slice_word"],["fn slice_word","slice_word"]),
 ("S","en","Locate `trash_rm`.",["src/fs_tools.rs::trash_rm"],["fn trash_rm","trash_rm"]),
 ("S","zh","幫我定位 `graphql_result`",["src/gh.rs::graphql_result"],["fn graphql_result","graphql_result"]),
 ("P","en","Where does the background service persist its accumulated counters to disk without risking a half-written file?",["src/daemon.rs::flush_stats_atomic"],["flush.*stats","stats.*atomic","rename.*stats"]),
 ("P","zh","刪除指令的目標被改丟到垃圾桶是在哪裡做的？",["src/fs_tools.rs::trash_rm","src/fs_tools.rs::move_path_to_trash"],["trash","move.*trash"]),
 ("P","en","How are access tokens and passwords masked before a command line gets logged?",["src/ipc.rs::redact_secrets"],["redact","secret|token.*mask","sanitiz"]),
 ("P","zh","只接受同一個使用者的行程連上 socket 的檢查在哪？",["src/ipc.rs::peer_is_self","src/ipc.rs::peer_uid"],["peer.*uid|getpeereid","same user|geteuid"]),
 ("P","en","What decides which directories git metadata lives in when you start somewhere inside a linked worktree?",["src/complete.rs::resolve_git_dirs"],["gitdir","commondir|common_dir","worktree"]),
 ("P","zh","使用者按 Tab 時，補全路徑並跳脫特殊字元的地方",["src/complete.rs::complete_path"],["complete.*path","escape","fn complete"]),
 ("P","en","Which code turns a pasted multi-line block from the terminal into input without executing each line?",["src/editor.rs::read_bracketed_paste"],["paste","201~","bracketed"]),
 ("P","zh","中文等寬字元佔兩格時，提示列游標位置是怎麼算的？",["src/editor.rs::put_char","src/editor.rs::visible_width","src/editor.rs::put_text","src/editor.rs::cursor_pos"],["char_width|wcwidth","visible_width|cursor.*col","wide"]),
 ("P","en","Where do we expand something like {1..5} or {a,b} into several words?",["src/expand.rs::expand_braces_into","src/expand.rs::find_expandable_brace","src/expand.rs::parse_brace_seq"],["brace","\\{a,b\\}|expand.*brace","sequence"]),
 ("P","zh","$((...)) 裡的算術運算是哪一段程式在計算？",["src/expand.rs::arithmetic"],["arithmetic","\\$\\(\\(","fn arith"]),
 ("P","en","When a suspended job is resumed or killed with %n, where is the signal delivered?",["src/shell.rs::signal_job"],["SIGCONT","kill\\(.*job|job.*signal","fn .*job"]),
 ("P","zh","子行程暫停（Ctrl-Z）後，整個工作被標記為停止的地方",["src/shell.rs::job_stopped"],["WIFSTOPPED|stopped","SIGTSTP","job.*stop"]),
 ("P","en","Where is the check that stops a force push before anything runs?",["src/guard.rs::git_push"],["force.*push|push.*force","--force","fn git_push"]),
 ("P","zh","決定某個指令是否只讀、可以安全地重跑比對的邏輯",["src/rollout.rs::is_readonly_simple_cmd","src/rollout.rs::is_readonly_pipeline","src/rollout.rs::is_strictly_readonly_program","src/rollout.rs::maybe_shadow_compare"],["read.?only","readonly","shadow.*compare"]),
 ("P","en","Limiting how many expensive builds run at once across sessions: where does a client wait for permission?",["src/ipc.rs::acquire_gate","src/ipc.rs::try_gate"],["concurren|gate","acquire","slot"]),
 ("P","zh","daemon 目錄權限不安全時拒絕使用的判斷",["src/ipc.rs::private_dir_meta","src/ipc.rs::trusted_daemon_dir","src/daemon.rs::prepare_private_dir"],["0o700|0700","trusted.*dir|private.*dir","permission"]),
 ("P","en","How does the shell hand a failing script construct over to the real zsh and collect its result?",["src/shell.rs::in_zsh","src/shell.rs::zsh_value"],["zsh -|\"zsh\"","in_zsh|fallback.*zsh","run.*zsh"]),
 ("P","zh","向 GitHub 發 HTTP 請求時，跨網域轉址不帶認證資訊的處理",["src/curl_ffi.rs::request"],["redirect","authorization.*origin|same.*origin","location"]),
 ("P","en","Where is the old settings value saved so turning the feature off can put it back?",["src/rollout.rs::cmd_on","src/rollout.rs::write_backup_state","src/rollout.rs::cmd_off"],["backup","restore","settings.*json"]),
 ("P","zh","把 `git push` 直接在 rush 內執行、遇到不支援的參數就交給原版 git 的入口",["src/git/write.rs::cmd_push"],["cmd_push|fn push","send-pack|receive-pack","push.*fallback"]),
]

HELIX = [
 ("S","en","Where is `detect_indent_and_line_ending` defined?",["helix-view/src/document.rs::detect_indent_and_line_ending"],["fn detect_indent_and_line_ending","detect_indent_and_line_ending"]),
 ("S","zh","`launch_language_servers` 的實作在哪裡？",["helix-view/src/editor.rs::launch_language_servers"],["fn launch_language_servers","launch_language_servers"]),
 ("S","en","Show me `goto_treesitter_object`.",["helix-core/src/movement.rs::goto_treesitter_object"],["fn goto_treesitter_object","goto_treesitter_object"]),
 ("S","zh","請找出 `find_split_in_direction` 這個方法",["helix-view/src/tree.rs::find_split_in_direction"],["fn find_split_in_direction","find_split_in_direction"]),
 ("S","en","Find the definition of `merge_partial_keys`.",["helix-term/src/keymap.rs::merge_partial_keys"],["fn merge_partial_keys","merge_partial_keys"]),
 ("S","zh","我要改 `jump_duration_backward`，它在哪個檔案？",["helix-core/src/history.rs::jump_duration_backward"],["fn jump_duration_backward","jump_duration_backward"]),
 ("S","en","Where is `build_theme_values` implemented?",["helix-view/src/theme.rs::build_theme_values"],["fn build_theme_values","build_theme_values"]),
 ("S","zh","`fetch_grammar` 定義在何處？",["helix-loader/src/grammar.rs::fetch_grammar"],["fn fetch_grammar\\b","fetch_grammar"]),
 ("S","en","Locate `change_by_selection`.",["helix-core/src/transaction.rs::change_by_selection"],["fn change_by_selection","change_by_selection"]),
 ("S","zh","幫我定位 `toggle_line_comments`",["helix-core/src/comment.rs::toggle_line_comments"],["fn toggle_line_comments","toggle_line_comments"]),
 ("S","en","I want to read `text_pos_at_screen_coords`.",["helix-view/src/view.rs::text_pos_at_screen_coords"],["fn text_pos_at_screen_coords","text_pos_at_screen_coords"]),
 ("S","zh","`text_document_did_change` 寫在哪？",["helix-lsp/src/client.rs::text_document_did_change"],["fn text_document_did_change","text_document_did_change"]),
 ("P","en","How does the editor guess whether a file uses tabs or spaces, and how wide?",["helix-core/src/indent.rs::auto_detect_indent_style"],["detect.*indent","indent.?style","tabs.*spaces"]),
 ("P","zh","存檔時把文字轉回原本的字元編碼並寫出的程式在哪？",["helix-view/src/document.rs::to_writer","helix-view/src/document.rs::save_impl"],["encod.*writ|to_writer","encoder","fn save"]),
 ("P","en","Where is the byte-order mark handled when a file is written out or read in?",["helix-view/src/document.rs::apply_bom","helix-view/src/document.rs::read_and_detect_encoding"],["\\bbom\\b|_bom","byte.?order","encoding"]),
 ("P","zh","復原（undo）到某段時間以前的版本是怎麼找到對應修訂的？",["helix-core/src/history.rs::jump_instant","helix-core/src/history.rs::jump_duration_backward","helix-core/src/history.rs::revision_closer_to_instant"],["instant|duration","earlier","revision"]),
 ("P","en","Turning text typed by the user such as '5 minutes' into a time span.",["helix-core/src/history.rs::parse_human_duration"],["parse.*duration","minutes?|\\bsec","duration"]),
 ("P","zh","用 CamelCase 或底線切分單字時，判斷分界點的地方",["helix-core/src/movement.rs::is_sub_word_boundary"],["sub.?word","boundary","camel"]),
 ("P","en","When the cursor moves up or down through soft-wrapped lines, how is the target position computed?",["helix-core/src/movement.rs::move_vertically_visual"],["vertical.*visual|visual.*vertical","soft.?wrap","move_vertically"]),
 ("P","zh","關閉分割視窗時，要怎麼重新決定哪個視窗取得焦點？",["helix-view/src/tree.rs::remove"],["focus","fn remove","close.*split"]),
 ("P","en","Which function lays out the rectangles of all split panes after the terminal is resized?",["helix-view/src/tree.rs::recalculate"],["recalculate","resize","area.*split|layout"]),
 ("P","zh","跳轉清單（jumplist）裡的位置在文件被編輯後如何跟著調整？",["helix-view/src/view.rs::apply"],["jumplist|JumpList","fn apply","map.*pos"]),
 ("P","en","How are two successive edit sets merged into a single one?",["helix-core/src/transaction.rs::compose"],["compose","merge.*change","ChangeSet"]),
 ("P","zh","產生反向操作以便復原一組變更的函式",["helix-core/src/transaction.rs::invert"],["invert","revert|reverse","undo"]),
 ("P","en","Where do we ask a language server to stop politely and give up if it takes too long?",["helix-view/src/editor.rs::close_language_servers","helix-lsp/src/client.rs::shutdown_and_exit","helix-lsp/src/client.rs::force_shutdown"],["shutdown","timeout","close.*language"]),
 ("P","zh","收到 Ctrl-Z 或終端機暫停訊號時，編輯器如何還原畫面再繼續？",["helix-term/src/application.rs::handle_signals"],["SIGTSTP|SIGCONT","signal","suspend"]),
 ("P","en","Where is a theme that extends another theme combined with its parent?",["helix-view/src/theme.rs::load_theme","helix-view/src/theme.rs::merge_themes"],["inherit","merge.*theme","parent.*theme"]),
 ("P","zh","尋找游標所在位置外層成對括號的邏輯",["helix-core/src/surround.rs::find_nth_closest_pairs_pos","helix-core/src/surround.rs::find_nth_closest_pairs_plain","helix-core/src/surround.rs::find_nth_open_pair"],["closest.*pair","surround","bracket|pair"]),
 ("P","en","How is the version of a file as it was in the last commit fetched to show change markers in the gutter?",["helix-vcs/src/git.rs::get_diff_base","helix-vcs/src/git.rs::find_file_in_commit"],["diff_base","HEAD|head_commit","blob"]),
 ("P","zh","決定設定檔、主題、查詢檔這類執行期資源要到哪些資料夾找",["helix-loader/src/lib.rs::runtime_dirs","helix-loader/src/lib.rs::runtime_file","helix-loader/src/lib.rs::prioritize_runtime_dirs"],["runtime.*dir","HELIX_RUNTIME","runtime"]),
 ("P","en","Where are code actions from the server grouped and ordered by their kind before being listed?",["helix-term/src/commands/lsp.rs::action_category","helix-term/src/commands/lsp.rs::code_action","helix-term/src/commands/lsp.rs::action_preferred"],["code.?action","quickfix","sort.*action"]),
 ("P","zh","放大或減少游標所選的數字或日期",["helix-term/src/commands.rs::increment_impl","helix-term/src/commands.rs::decrement","helix-term/src/commands.rs::increment"],["increment|decrement","number.*(add|increase)","date"]),
]


def main():
    out = []
    for repo, rows in (("rush", RUSH), ("helix", HELIX)):
        for i, (cat, lang, q, ans, grep) in enumerate(rows):
            out.append({
                "id": f"{repo}-{i + 1:02d}", "repo": repo, "category": cat, "lang": lang,
                # 每三題留一題不參與調整；語言交錯，所以兩種語言都有。
                "split": "heldout" if i % 3 == 2 else "dev",
                "question": q, "answers": ans, "grep": grep,
            })
    path = pathlib.Path(__file__).parent.parent / "questions.jsonl"
    path.write_text("".join(json.dumps(x, ensure_ascii=False) + "\n" for x in out))


if __name__ == "__main__":
    main()
