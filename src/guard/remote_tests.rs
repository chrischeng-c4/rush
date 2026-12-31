//! Remote deletion through `gh` and `glab`. Only the decision is made: nothing runs.

use super::*;
use crate::parser::parse;

fn denied(cmd: &str) -> bool {
    matches!(check(&parse(cmd).unwrap()), Verdict::Deny(_))
}

#[track_caller]
fn assert_all(cases: &[&str], want: bool) {
    let wrong: Vec<&&str> = cases.iter().filter(|c| denied(c) != want).collect();
    assert!(wrong.is_empty(), "expected denied={want}: {wrong:#?}");
}

fn argv_denied(args: &[&str]) -> bool {
    let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    deny_argv(&argv).is_some()
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("rush-remote-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }

    fn file(&self, name: &str, body: &str) -> String {
        let p = self.0.join(name);
        std::fs::write(&p, body).unwrap();
        p.display().to_string()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const DEL: &str = "mutation { deleteIssue(input: {issueId: \"x\"}) { clientMutationId } }";

#[test]
fn repo_delete_with_a_flag_that_skips_the_confirmation() {
    assert_all(
        &[
            "gh repo delete acme/demo --yes",
            "gh repo delete --yes acme/demo",
            "gh repo delete --yes",
            "gh repo delete acme/demo --yes=true",
            "gh repo delete acme/demo --yes=1",
            "gh repo delete acme/demo --confirm",
            "gh repo delete acme/demo --confirm=true",
            "gh repo delete acme/demo -y",
            "gh -R acme/demo repo delete --yes",
            "gh repo -R acme/demo delete --yes",
            "gh --repo=acme/demo repo delete --yes",
            "gh --hostname ghe.example repo delete acme/demo --yes",
            "glab repo delete acme/demo --yes",
            "glab repo delete acme/demo -y",
            "glab repo delete -y acme/demo",
            "glab project delete acme/demo -y",
            "glab project delete acme/demo --yes=true",
            "glab -R acme/demo repo delete --yes",
            "glab --hostname gl.example repo delete acme/demo -y",
            "glab repo delete acme/demo -hy",
            "/opt/homebrew/bin/gh repo delete acme/demo --yes",
            "g\"h\" re'po' del\\ete acme/demo --y'es'",
            "env gh repo delete acme/demo --yes",
            "command glab repo delete acme/demo -y",
            "exec gh repo delete acme/demo --yes",
            "timeout 5 gh repo delete acme/demo --yes",
            "nice -n 5 gh repo delete acme/demo --yes",
            "echo acme/demo | xargs -I{} gh repo delete {} --yes",
            "sh -c 'gh repo delete acme/demo --yes'",
            "bash -lc 'glab project delete acme/demo -y'",
            "eval 'gh repo delete acme/demo --yes'",
            "echo \"$(gh repo delete acme/demo --yes)\"",
            "true | gh repo delete acme/demo --yes",
            "find . -name x -exec gh repo delete acme/demo --yes \\;",
            "R=acme/demo; gh repo delete \"$R\" --yes",
        ],
        true,
    );
    assert!(argv_denied(&["gh", "repo", "delete", "acme/demo", "--yes"]));
    assert!(argv_denied(&["glab", "repo", "delete", "acme/demo", "-y"]));
}

#[test]
fn repo_delete_that_still_asks_and_daily_commands() {
    assert_all(
        &[
            "gh repo delete acme/demo",
            "gh repo delete acme/demo --yes=false",
            "glab repo delete acme/demo -y=false",
            "glab repo delete acme/demo",
            "gh repo delete -- --yes",
            "gh repo view acme/demo",
            "gh repo clone acme/demo",
            "gh repo create acme/demo --private",
            "gh search repos delete --limit 1",
            "gh issue comment 1 -b \"delete the repo --yes\"",
            "gh issue create -t 'repo delete' -b --yes",
            "gh release list",
            "glab mr create -t 'delete repo' -y",
            "glab repo view acme/demo",
            "gh api repos/acme/demo",
            "echo gh repo delete acme/demo --yes",
        ],
        false,
    );
}

#[test]
fn graphql_delete_mutations() {
    let cases: Vec<String> = [
        "gh api graphql -f query='mutation { deleteIssue(input:{}) { x } }'",
        "gh api graphql -F query='mutation{deleteRef(input:{refId:\"a\"}){x}}'",
        "gh api graphql --raw-field query='mutation { deleteProjectV2(input:{}) { x } }'",
        "gh api graphql --field=query='mutation { deleteProjectV2(input:{}) { x } }'",
        "gh api graphql -fquery='mutation { deleteIssue { x } }'",
        "gh api graphql -f=query='mutation { deleteIssue { x } }'",
        "gh api graphql -if query='mutation { deleteIssue { x } }'",
        "gh api -f query='mutation { deleteIssue { x } }' graphql",
        "gh api /graphql -f query='mutation { deleteIssue { x } }'",
        "gh api https://api.github.com/graphql -f query='mutation { deleteIssue { x } }'",
        "gh api --hostname ghe.example graphql -f query='mutation { deleteIssue { x } }'",
        "gh api -H 'a: b' --jq .data graphql -f query='mutation { deleteIssue { x } }'",
        "gh api graphql -f query='mutation M($id: ID!) { gone: deleteIssue(input:{issueId:$id}) { x } }' -F id=1",
        "gh api graphql -f query='mutation { DeleteIssue { x } }'",
        "gh api graphql -f query='mutation { a: addStar { x } b: deleteIssue { x } }'",
        "gh api graphql -f query='mutation { ...F } fragment F on Mutation { deleteIssue { x } }'",
        "gh api graphql -f query='fragment F on Mutation { ...G } mutation { ...F } fragment G on Mutation { deleteIssue { x } }'",
        "gh api graphql -f query='mutation { ... on Mutation { deleteIssue { x } } }'",
        "gh api graphql -f query='mutation { ... @include(if: true) { deleteIssue { x } } }'",
        "gh api graphql -f query='query Q { viewer { login } } mutation M { deleteIssue { x } }'",
        "gh api graphql -f query='query Q { viewer { login } } mutation M { deleteIssue { x } }' -f operationName=M",
        "gh api graphql -f query='query Q { viewer { login } } mutation M { deleteIssue { x } }' -f operationName=Nope",
        "gh api graphql -f query='# c\nmutation { # d\n deleteIssue { x } }'",
        "gh api graphql -f query=\"mutation { deleteIssue(input:{issueId:\\\"$ID\\\"}) { x } }\"",
        "gh api graphql -f query=\"$(cat <<'EOF'\nmutation { deleteIssue { x } }\nEOF\n)\"",
        "gh api graphql -F query=@- <<'EOF'\nmutation { deleteIssue { x } }\nEOF",
        "gh api graphql --input - <<'EOF'\n{\"query\": \"mutation { deleteIssue { x } }\"}\nEOF",
        "echo 'mutation { deleteIssue { x } }' | gh api graphql -F query=@-",
        "Q='mutation { deleteIssue { x } }'; gh api graphql -f query=\"$Q\"",
        "gh api \"$EP\" -f query='mutation { deleteIssue { x } }'",
        "glab api graphql -f query='mutation { projectDelete(input:{}) { x } }'",
        "glab api graphql -f query='mutation { destroyNote(input:{}) { x } }'",
        "glab api graphql -f query='mutation { containerRepositoryDestroy { x } }'",
        "glab api graphql -f query='mutation { deletePackage { x } }'",
        "glab api graphql --form query='mutation { projectDelete { x } }'",
        "glab api -R acme/demo graphql -f query='mutation { epicBoardDestroy { x } }'",
        "env gh api graphql -f query='mutation { deleteIssue { x } }'",
        "timeout 5 gh api graphql -f query='mutation { deleteIssue { x } }'",
        "sh -c \"gh api graphql -f query='mutation { deleteIssue { x } }'\"",
        "true | xargs gh api graphql -f query='mutation { deleteIssue { x } }'",
        // cannot be parsed: a mutation and a name that deletes
        "gh api graphql -f query='mutation { deleteIssue('",
        "gh api graphql --input - <<'EOF'\n{\n  \"query\": \"mutation { deleteIssue { x } }\"\n}\nEOF",
        "gh api -F id=\"$ID\" graphql -f query='mutation { deleteIssue { x } }'",
        "gh api -Fid=\"$ID\" graphql -f query='mutation { deleteIssue { x } }'",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let cases: Vec<&str> = cases.iter().map(String::as_str).collect();
    assert_all(&cases, true);
    assert!(argv_denied(&[
        "gh",
        "api",
        "graphql",
        "-f",
        &format!("query={DEL}")
    ]));
}

#[test]
fn graphql_reads_and_daily_mutations() {
    assert_all(
        &[
            "gh api graphql -f query='query { viewer { login } }'",
            "gh api graphql -f query='{ repository(owner:\"a\",name:\"b\") { deleteBranchOnMerge } }'",
            "gh api graphql -f query='mutation { resolveReviewThread(input:{threadId:\"x\"}) { thread { id } } }'",
            "gh api graphql -f query='mutation { addComment(input:{body:\"deleteIssue\"}) { x } }'",
            "gh api graphql -f query='mutation { enablePullRequestAutoMerge(input:{}) { x } }'",
            "gh api graphql -f query='mutation { removeReaction(input:{}) { x } }'",
            "gh api graphql -f query='mutation { updateRepository(input:{}) { repository { deleteBranchOnMerge } } }'",
            "gh api graphql -f query='mutation { deleted: addStar { x } }'",
            "gh api graphql -f query='mutation { addStar(input:{note:\"\"\" } deleteIssue \"\"\"}) { x } }'",
            "gh api graphql -f query='mutation { addStar { x } } # deleteIssue'",
            "gh api graphql -f query='query Q { viewer { login } } mutation M { deleteIssue { x } }' -f operationName=Q",
            "gh api graphql -f query='mutation($b: String) { addComment(input:{body:$b}) { x } }' -f b='mutation { deleteIssue { x } }'",
            "gh api graphql -F owner=a -f query='query($owner: String!) { user(login:$owner) { id } }'",
            "gh api graphql -f query=\"$Q\"",
            "gh api graphql -F query=@-",
            "cat q.graphql | gh api graphql -F query=@-",
            "jq -n '{}' | gh api graphql --input -",
            "gh api graphql -F query=@/nonexistent-rush/q.graphql",
            "echo 'query { viewer { login } }' | gh api graphql -F query=@-",
            "gh api graphql -F query=@- <<'EOF'\nquery { repository { deleteBranchOnMerge } }\nEOF",
            "echo delete; gh api graphql -f query=\"$Q\"",
            "gh api repos/acme/demo -f query='mutation { deleteIssue { x } }'",
            "glab api graphql -f query='mutation { awardEmojiRemove(input:{}) { x } }'",
            "glab api graphql -f query='query { project { id } }'",
            "gh issue comment 1 -b 'mutation { deleteIssue { x } }'",
        ],
        false,
    );
}

#[test]
fn graphql_from_files() {
    let d = Dir::new("files");
    let del = d.file("del.graphql", DEL);
    let ok = d.file("ok.graphql", "query { viewer { login } }");
    let body = d.file(
        "body.json",
        "{\"query\":\"mutation { deleteIssue { x } }\"}",
    );
    let ok_body = d.file("ok.json", "{\"query\":\"query { viewer { login } }\"}");
    let picked = d.file(
        "picked.json",
        "{\"query\":\"query Q { a } mutation M { deleteIssue { x } }\",\"operationName\":\"Q\"}",
    );
    let batch = d.file(
        "batch.json",
        "[{\"query\":\"query { a }\"},{\"query\":\"mutation { projectDelete { x } }\"}]",
    );
    let large = d.file("large.graphql", &" ".repeat(2 << 20));
    let fifo = d.0.join("fifo");
    let c = std::ffi::CString::new(fifo.display().to_string()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);

    let deny = [
        format!("gh api graphql -F query=@{del}"),
        format!("gh api graphql --field query=@{del}"),
        format!("gh api graphql -Fquery=@{del}"),
        format!("gh api graphql --input {body}"),
        format!("gh api graphql --input={body}"),
        format!("glab api graphql -F query=@{del}"),
        format!("glab api graphql --input {batch}"),
        format!("gh api graphql -F query=@- < {del}"),
        format!("gh api graphql --input - < {body}"),
    ];
    assert_all(&deny.iter().map(String::as_str).collect::<Vec<_>>(), true);
    let allow = [
        format!("gh api graphql -F query=@{ok}"),
        format!("gh api graphql --input {ok_body}"),
        format!("gh api graphql --input {picked}"),
        // `-f` does not read a file
        format!("gh api graphql -f query=@{del}"),
        // not read: too large, not a regular file
        format!("gh api graphql -F query=@{large}"),
        format!("gh api graphql -F query=@{}", fifo.display()),
        "gh api graphql -F query=@/dev/stdin".to_string(),
        "gh api graphql --input /dev/zero".to_string(),
    ];
    assert_all(&allow.iter().map(String::as_str).collect::<Vec<_>>(), false);
    assert!(argv_denied(&[
        "gh",
        "api",
        "graphql",
        "-F",
        &format!("query=@{del}")
    ]));
}

#[test]
fn a_file_written_by_the_same_command() {
    let d = Dir::new("written");
    let p = d.0.join("new.graphql").display().to_string();
    let cmd = format!("cat > {p} <<'EOF'\n{DEL}\nEOF\ngh api graphql -F query=@{p}");
    assert!(denied(&cmd));
}

/// The rule for text that rush cannot read.
#[test]
fn unreadable_text() {
    for text in [
        "gh repo delete acme/demo --yes",
        "glab project delete acme/demo -y",
        "gh api graphql -f query='mutation { deleteIssue { x } }'",
        "glab api graphql -f query='mutation { containerRepositoryDestroy { x } }'",
    ] {
        assert!(deny_text(text).is_some(), "{text}");
    }
    for text in [
        "gh repo view acme/demo",
        "gh repo delete acme/demo",
        "gh api graphql -f query='query { repository { deleteBranchOnMerge } }'",
        "gh api graphql -f query='mutation { addStar { x } }'",
    ] {
        assert!(deny_text(text).is_none(), "{text}");
    }
}

#[test]
fn confirmation_flags_joined_with_repo() {
    assert_all(
        &[
            "gh repo delete -yR acme/demo",
            "glab repo delete -yR acme/demo",
            "gh repo delete acme/demo --yes=T",
        ],
        true,
    );
    assert_all(&["glab repo delete -Ry", "gh repo delete -Ry"], false);
}

#[test]
fn fragments_that_use_each_other() {
    assert_all(
        &["gh api graphql -f query='mutation { ...A } fragment A on M { ...B } fragment B on M { ...A deleteIssue { x } }'"],
        true,
    );
    assert_all(
        &["gh api graphql -f query='mutation { ...A } fragment A on M { ...B } fragment B on M { ...A addStar { x } }'"],
        false,
    );
}

#[test]
fn request_bodies_that_are_hard_to_read() {
    let d = Dir::new("bodies");
    // a delete mutation with escaped letters
    let escaped = "mutation { \\u0064eleteIssue { x } }";
    let q = |doc: &str| format!("\"query\":\"{doc}\"");
    let deep = format!("{}{}", "[".repeat(80), "]".repeat(80));
    let deny = [
        d.file(
            "bom.json",
            &format!("\u{feff}{{{}}}", q("mutation { deleteIssue { x } }")),
        ),
        d.file(
            "key.json",
            "{\"\\u0071uery\":\"mutation { deleteIssue { x } }\"}",
        ),
        d.file(
            "twice.json",
            &format!("{{{},{}}}", q("query { a }"), q(escaped)),
        ),
        d.file("deep.json", &format!("{{{},\"v\":{deep}}}", q(escaped))),
        d.file(
            "surrogate.json",
            &format!("{{{},\"v\":\"\\ud800\"}}", q(escaped)),
        ),
        d.file(
            "control.json",
            &format!("{{{},\"v\":\"\u{1}\"}}", q(escaped)),
        ),
        d.file(
            "lines.json",
            &format!("{{{},\"v\":{deep}}}", q("mutation {\\ndeleteIssue { x } }")),
        ),
    ];
    let cases: Vec<String> = deny
        .iter()
        .map(|p| format!("gh api graphql --input {p}"))
        .collect();
    assert_all(&cases.iter().map(String::as_str).collect::<Vec<_>>(), true);
}

#[test]
fn large_files_are_scanned() {
    let d = Dir::new("large");
    let pad = "#".repeat(2 << 20);
    let del = d.file("del.graphql", &format!("{pad}\n{DEL}"));
    let ok = d.file(
        "ok.graphql",
        &format!("{pad}\nmutation {{ addStar {{ x }} }}"),
    );
    let body = d.file(
        "del.json",
        &format!("{{\"pad\":\"{pad}\",\"query\":\"mutation {{\\n\\u0064eleteIssue {{ x }} }}\"}}"),
    );
    assert_all(
        &[
            &format!("gh api graphql -F query=@{del}"),
            &format!("gh api graphql --input {body}"),
            &format!("gh api graphql -F query=@- < {del}"),
        ],
        true,
    );
    assert_all(&[&format!("gh api graphql -F query=@{ok}")], false);
}

#[test]
fn files_named_from_another_directory() {
    let d = Dir::new("chdir");
    d.file("q.graphql", DEL);
    let dir = d.0.display().to_string();
    let ok = Dir::new("chdir-ok");
    ok.file("q.graphql", "query { a }");
    let ok = ok.0.display().to_string();
    let gh = "gh api graphql -F query=@q.graphql";
    let deny = [
        format!("env -C {dir} {gh}"),
        format!("env --chdir {dir} {gh}"),
        format!("env --chdir={dir} {gh}"),
        format!("env -C{dir} {gh}"),
        format!("env -iC {dir} {gh}"),
        format!("env -C {dir} sh -c '{gh}'"),
        format!("env --chdir {dir} gh repo delete acme/demo --yes"),
        format!("env -iC {dir} gh repo delete acme/demo --yes"),
    ];
    assert_all(&deny.iter().map(String::as_str).collect::<Vec<_>>(), true);
    assert_all(&[&format!("env -C {ok} {gh}")], false);

    // a name that is good from here, but not from where the command runs
    let up = "../".repeat(std::env::current_dir().unwrap().components().count());
    let rel = format!("{up}{}/q.graphql", dir.trim_start_matches('/'));
    let gh = format!("gh api graphql -F query=@{rel}");
    assert_all(&[&gh, &format!("sh -c '{gh}'")], true);
    // Known limit: the guard does not follow a change of directory, so it does not
    // read the file here. rush looks again with the real directory when it runs it.
    assert_all(
        &[
            &format!("cd sub && {gh}"),
            &format!("cd sub && sh -c '{gh}'"),
            &format!("sh -c 'cd sub && {gh}'"),
            &format!("env -C sub {gh}"),
            &format!("find . -execdir {gh} \\;"),
        ],
        false,
    );
}

#[test]
fn files_that_cat_and_links_give() {
    let d = Dir::new("cat");
    let del = d.file("del.graphql", DEL);
    let ok = d.file("ok.graphql", "query { a }");
    let link = d.0.join("link").display().to_string();
    std::os::unix::fs::symlink(&del, &link).unwrap();
    let dev = d.0.join("dev").display().to_string();
    std::os::unix::fs::symlink("/dev/stdin", &dev).unwrap();
    assert_all(
        &[
            &format!("sh -c 'gh api graphql -f query=\"$(cat {del})\"'"),
            &format!("sh -c 'gh api graphql -f query=\"$(<{del})\"'"),
            &format!("gh api graphql -f query=\"$(cat {del})\""),
            &format!("cat {del} | gh api graphql -F query=@-"),
            &format!("gh api graphql -F query=@{link}"),
        ],
        true,
    );
    assert_all(
        &[
            &format!("sh -c 'gh api graphql -f query=\"$(cat {ok})\"'"),
            &format!("cat {del}; gh api graphql -f query=\"$Q\""),
            &format!("gh api graphql -F query=@{dev}"),
        ],
        false,
    );
}

#[test]
fn gitlab_names() {
    let q = |name: &str| format!("glab api graphql -f query='mutation {{ {name} {{ x }} }}'");
    let deny = [
        "bulkDestroyJobArtifacts",
        "terraformStateDeletePermanently",
        "todoDeleteMany",
        "todoDeleteAllDone",
        "adminSidekiqQueuesDeleteJobs",
        "mergeTrainsDeleteCar",
        "projectBlobsRemove",
        "projectTextReplace",
        "vulnerabilitiesRemoveAllFromProject",
    ]
    .map(q);
    assert_all(&deny.iter().map(String::as_str).collect::<Vec<_>>(), true);
    let allow = [
        "awardEmojiRemove",
        "workItemRemoveLinkedItems",
        "runnerCacheClear",
        "createNote",
        // withdraws the own "request changes" of a review; no data goes away
        "mergeRequestDestroyRequestedChanges",
    ]
    .map(q);
    assert_all(&allow.iter().map(String::as_str).collect::<Vec<_>>(), false);
}

#[test]
fn endpoint_spellings() {
    let q = "-f query='mutation { deleteIssue { x } }'";
    let gh = |ep: &str| format!("gh api '{ep}' {q}");
    let deny = [
        "//graphql",
        "./graphql",
        "/./graphql",
        "x/../graphql",
        "graphql/",
        "graphql/.",
        "graph%71l",
        "%2Fgraphql",
        "./%2e/graphql",
        "../graphql",
        "../../api/graphql",
        "api/graphql",
        "/api/graphql",
        "https://h.invalid/api/graphql",
    ]
    .map(gh);
    assert_all(&deny.iter().map(String::as_str).collect::<Vec<_>>(), true);
    let allow = [
        "//h.invalid/graphql",
        "repos/acme/graphql",
        "graphql/../repos/acme/demo",
    ]
    .map(gh);
    assert_all(&allow.iter().map(String::as_str).collect::<Vec<_>>(), false);
}

#[test]
fn env_options_that_take_a_value() {
    let gh = "gh repo delete acme/demo --yes";
    let deny: Vec<String> = [
        "--unset NAME",
        "--unset=NAME",
        "-u NAME",
        "-a NAME",
        "--argv0 NAME",
        "-ia NAME",
        "-iu NAME",
        "-iP /bin",
        "-i --unset NAME -a x",
    ]
    .iter()
    .map(|o| format!("env {o} {gh}"))
    .chain([
        format!("env -iS '{gh}'"),
        format!("env --unset NAME -S '{gh}'"),
        format!("env -ia x -S '{gh}'"),
        "env --unset NAME rm -rf /etc/outside-zz".to_string(),
        "env -a NAME sudo true".to_string(),
        // the value was read as the program before, and that stays denied
        "env --unset sudo ls".to_string(),
        "env -iu sudo ls".to_string(),
    ])
    .collect();
    assert_all(&deny.iter().map(String::as_str).collect::<Vec<_>>(), true);
    assert_all(
        &["env --unset NAME gh repo view acme/demo", "env -a x ls -la"],
        false,
    );
}

#[test]
fn env_split_string_after_chdir() {
    let d = Dir::new("split");
    d.file("q.graphql", DEL);
    let ok = Dir::new("split-ok");
    ok.file("q.graphql", "query { a }");
    let gh = "gh api graphql -F query=@q.graphql";
    let cmd = |dir: &Dir, o: &str| format!("env {o} {} -S '{gh}'", dir.0.display());
    assert_all(
        &[&cmd(&d, "-C"), &cmd(&d, "--chdir"), &cmd(&d, "-iC")],
        true,
    );
    assert_all(&[&cmd(&ok, "-C")], false);
}

#[test]
fn the_total_that_is_read_has_a_limit() {
    let d = Dir::new("budget");
    let del = d.file("del.graphql", DEL);
    let big = d.0.join("big").display().to_string();
    std::fs::File::create(&big)
        .unwrap()
        .set_len(16 << 20)
        .unwrap();
    let read = |f: &str| format!("gh api graphql -F query=@{f}; ");
    let three = format!("{}{}", read(&big).repeat(3), read(&del));
    let four = format!("{}{}", read(&big).repeat(4), read(&del));
    assert!(denied(&three));
    // past the limit a file counts as not seen
    assert!(!denied(&four));
    // each judgement has its own limit
    assert!(denied(&read(&del)));
}
