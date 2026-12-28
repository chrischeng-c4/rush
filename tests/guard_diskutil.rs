//! Issue 367: the guard lets the read-only forms of `diskutil` through. See
//! docs/issues/038-guard-diskutil-read-only.md.
//!
//! No command of these tests can destroy anything: the dangerous programs are stand-ins
//! that only write a log, and every disk name is one that does not exist.

mod common;

use common::guard::{runs, Env, ENTRIES};

#[test]
fn the_read_only_forms_run_with_their_arguments() {
    let env = Env::new("diskutil-reads");
    let bin = env.sb.stand_ins.dir().display().to_string();
    let full = format!("{bin}/diskutil list");
    runs(
        &env,
        &ENTRIES,
        &[
            ("diskutil list", "RAN diskutil list\n"),
            (
                "diskutil list -plist external physical rush-no-such-disk",
                "RAN diskutil list -plist external physical rush-no-such-disk\n",
            ),
            (
                "diskutil info rush-no-such-disk",
                "RAN diskutil info rush-no-such-disk\n",
            ),
            (
                "diskutil info -plist /Volumes/rush-no-such",
                "RAN diskutil info -plist /Volumes/rush-no-such\n",
            ),
            ("diskutil info -all", "RAN diskutil info -all\n"),
            ("diskutil apfs list", "RAN diskutil apfs list\n"),
            (
                "diskutil apfs list -plist rush-no-such-disk",
                "RAN diskutil apfs list -plist rush-no-such-disk\n",
            ),
            (
                "diskutil apfs listSnapshots -plist rush-no-such-disk",
                "RAN diskutil apfs listSnapshots -plist rush-no-such-disk\n",
            ),
            (&full, "RAN diskutil list\n"),
            ("command diskutil list", "RAN diskutil list\n"),
            ("env X=1 diskutil list", "RAN diskutil list\n"),
            ("'diskutil' 'list'", "RAN diskutil list\n"),
            ("\\diskutil li\\st", "RAN diskutil list\n"),
            ("sh -c 'diskutil list'", "RAN diskutil list\n"),
            ("eval 'diskutil apfs list'", "RAN diskutil apfs list\n"),
            ("diskutil list | cat", "RAN diskutil list\n"),
            ("x=$(diskutil list)", "RAN diskutil list\n"),
        ],
    );
}

#[test]
fn a_device_known_when_it_runs_is_checked_then() {
    let env = Env::new("diskutil-device");
    runs(
        &env,
        &["agent", "zsh"],
        &[(
            "d=rush-no-such-disk; diskutil info \"$d\"",
            "RAN diskutil info rush-no-such-disk\n",
        )],
    );
    env.denied(&[
        "d=-force; diskutil info \"$d\"",
        "sh -c 'diskutil info \"$1\"' sh rush-no-such-disk",
    ]);
}

#[test]
fn every_other_form_stays_denied() {
    let env = Env::new("diskutil-other");
    env.denied(&[
        "diskutil",
        "diskutil eraseDisk JHFS+ x rush-no-such-disk",
        "diskutil partitionDisk rush-no-such-disk 1 GPT JHFS+ x 0",
        "diskutil unmount rush-no-such-disk",
        "diskutil apfs",
        "diskutil apfs deleteSnapshot rush-no-such-disk -xid 1",
        "diskutil apfs deleteVolume rush-no-such-disk",
        "diskutil rushNoSuchVerb",
        "diskutil apfs rushNoSuchVerb",
        "diskutil activity",
        "diskutil listFilesystems",
        "diskutil LIST",
        "diskutil Info rush-no-such-disk",
        "diskutil information rush-no-such-disk",
        "diskutil ap list",
        "diskutil APFS list",
        "diskutil apfs listsnapshots rush-no-such-disk",
        "diskutil apfs listSnaps rush-no-such-disk",
        "diskutil apfs listVolumeSnapshots rush-no-such-disk",
        "diskutil quiet list",
        "diskutil -plist list",
        "diskutil apfs -plist list",
        "diskutil list -force",
        "diskutil info -force rush-no-such-disk",
        "diskutil apfs list -all",
        "diskutil list '' -x",
        "diskutil info {-force,rush-no-such-disk}",
        "diskutil {list,eraseDisk} rush-no-such-disk",
        "diskutil apfs {list,deleteVolume} rush-no-such-disk",
        "diskutil l?st",
        "DISKUTIL eraseDisk JHFS+ x rush-no-such-disk",
        "DISKUTIL list",
        "command diskutil eraseDisk JHFS+ x rush-no-such-disk",
        "env X=1 diskutil unmount rush-no-such-disk",
        "diskutil $'eraseDisk\\0list' rush-no-such-disk",
        "diskutil $'list\\0' rush-no-such-disk",
    ]);
}

#[test]
fn a_subcommand_made_when_it_runs_is_denied() {
    let env = Env::new("diskutil-made");
    env.denied(&[
        "v=list; diskutil $v",
        "diskutil \"$(echo list)\"",
        "diskutil `echo list`",
        "diskutil $rush_unset list",
        "diskutil apfs $rush_unset",
        "v=list; diskutil apfs \"$v\"",
        "echo list | xargs diskutil",
        "echo rush-no-such-disk | xargs diskutil info",
        "echo rush-no-such-disk | xargs -I{} diskutil info {}",
        "find . -maxdepth 0 -exec diskutil info {} ';'",
        "v=list; sh -c \"diskutil $v\"",
        "v=list; eval \"diskutil $v\"",
        "bash -c 'diskutil $0' list",
    ]);
}

#[test]
fn an_alias_cannot_replace_the_subcommand() {
    let env = Env::new("diskutil-alias");
    env.denied(&[
        "alias -g list=eraseDisk; eval 'diskutil list rush-no-such-disk'",
        "galiases[info]=eraseDisk; eval 'diskutil info rush-no-such-disk'",
        "alias diskutil='diskutil eraseDisk'; eval 'diskutil list'",
        "alias d=diskutil; eval 'd eraseDisk'",
        // however the alias is written, the command says `alias`
        "typeset 'galiases[list]=eraseDisk'; eval 'diskutil list rush-no-such-disk'",
        "set -A galiases list eraseDisk; eval 'diskutil list rush-no-such-disk'",
        "zsh -c 'read -A galiases <<< \"list eraseDisk\"; eval \"diskutil list d\"'",
        "alias -g l{i,}st=eraseDisk; eval 'diskutil list rush-no-such-disk'",
        "set -- list=eraseDisk; alias -g \"$@\"; eval 'diskutil list d'",
        "echo 'alias -g list=eraseDisk' > a.sh; source ./a.sh; eval 'diskutil list d'",
        "alias ll=ls; diskutil list",
    ]);
}

#[test]
fn a_command_without_diskutil_keeps_its_aliases() {
    let env = Env::new("diskutil-alias-none");
    for script in ["alias -g list=x; echo a", "alias ll=ls; unalias ll; echo a"] {
        let seen = env.run("zsh", script);
        assert!(!seen.stderr.contains("guard:"), "{script}: {}", seen.stderr);
    }
    runs(
        &env,
        &ENTRIES,
        &[("unalias -a; diskutil list", "RAN diskutil list\n")],
    );
}

/// The aliases of a snapshot are no part of the command.
#[test]
fn a_snapshot_with_aliases_is_no_reason() {
    let env = Env::new("diskutil-snapshot");
    std::fs::write(
        env.fx.dir.join("shell-snapshots/snapshot-zsh-1-r.sh"),
        format!(
            "export PATH='{}'\nalias -- ll='ls -l'\n",
            env.sb.stand_ins.path()
        ),
    )
    .unwrap();
    runs(
        &env,
        &["agent"],
        &[("diskutil list", "RAN diskutil list\n")],
    );
}

#[test]
fn a_text_that_runs_later_has_its_arguments_written() {
    let env = Env::new("diskutil-later");
    env.denied(&[
        "x='; diskutil eraseDisk rush-no-such-disk'; trap \"diskutil list $x\" EXIT",
        "trap \"diskutil list $(echo ';' diskutil eraseDisk rush-no-such-disk)\" EXIT",
        "trap \"diskutil info `echo -x`\" EXIT",
        "trap 'diskutil info \"$d\"' EXIT",
    ]);
    runs(
        &env,
        &ENTRIES,
        &[("trap 'diskutil list' EXIT", "RAN diskutil list\n")],
    );
}

#[test]
fn the_other_rules_are_the_same() {
    let env = Env::new("diskutil-rest");
    env.denied(&[
        "sudo diskutil list",
        "diskutil list; sudo true",
        "diskutil list && dd if=/dev/zero of=rush-no-such-disk",
        "diskutil list; mkfs.ext4 rush-no-such-disk",
        "diskutil list; rm -rf ../../outside",
        "diskutil list; git reset --hard",
    ]);
    // where only the text can be judged, `diskutil` in it is enough
    let seen = env.run("agent", "\"$rush_unset\"; diskutil list");
    assert_eq!(seen.code, Some(126), "{}", seen.stderr);
    assert_eq!(env.sb.stand_ins.log(), "");
}

/// A program that writes into a command string can change the verb after the guard read it.
#[test]
fn a_string_that_another_program_completes_is_denied() {
    let env = Env::new("diskutil-rewritten");
    env.denied(&[
        "echo eraseDisk | xargs -I list sh -c 'diskutil list rush-no-such-disk'",
        "echo eraseDisk | xargs -Ilist zsh -c 'diskutil list rush-no-such-disk'",
        "echo lx | xargs -I ist bash -c 'diskutil list rush-no-such-disk'",
        "echo eraseDisk | xargs -I info sh -c \"sh -c 'diskutil info -all'\"",
        "echo eraseDisk | xargs -I list env -S 'diskutil list rush-no-such-disk'",
        "X=xargs; echo eraseDisk | $X -I list sh -c 'diskutil list rush-no-such-disk'",
        "sh -c \"echo eraseDisk | xargs -I list sh -c 'diskutil list rush-no-such-disk'\"",
        "find . -maxdepth 0 -exec sh -c 'diskutil info {}' ';'",
    ]);
    runs(
        &env,
        &ENTRIES,
        &[(
            "diskutil list | xargs echo >/dev/null",
            "RAN diskutil list\n",
        )],
    );
}

/// The command says `alias`, and `diskutil` is only in a file that it reads.
#[test]
fn a_file_that_is_read_is_judged_by_the_command_around_it() {
    let env = Env::new("diskutil-sourced");
    std::fs::write(
        env.sb.work.join("g.sh"),
        "diskutil list rush-no-such-disk\n",
    )
    .unwrap();
    env.denied(&["galiases=(list eraseDisk); source ./g.sh"]);
}
