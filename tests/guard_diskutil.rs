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
            (
                "diskutil info -plist -all",
                "RAN diskutil info -plist -all\n",
            ),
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
            ("diskutil list | cat", "RAN diskutil list\n"),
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
        "diskutil list --",
        "diskutil info -",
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
fn a_text_that_runs_later_is_checked_when_it_runs() {
    let env = Env::new("diskutil-later");
    env.denied(&[
        "trap 'diskutil info \"-force\"' EXIT",
        "x=-force; trap 'diskutil info \"$x\"' EXIT",
        "trap 'diskutil list' EXIT; typeset -i q=1",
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
        "diskutil list; rm -rf ../../.Trash/saved",
        "diskutil list; git reset --hard",
    ]);
    // where only the text can be judged, `diskutil` in it is enough
    let seen = env.run("agent", "\"$rush_unset\"; diskutil list");
    assert_eq!(seen.code, Some(126), "{}", seen.stderr);
    assert_eq!(env.sb.stand_ins.log(), "");
}

#[test]
fn a_command_string_is_denied() {
    let env = Env::new("diskutil-string");
    env.denied(&[
        "sh -c 'diskutil list'",
        "eval 'diskutil list'",
        "alias ll=ls; eval 'diskutil list'",
        "alias -g list=eraseDisk; diskutil list rush-no-such-disk",
        "echo d | xargs -n1 sh -c 'diskutil list'",
        "env -S 'diskutil list'",
        "sh <<EOF\ndiskutil list\nEOF",
        "sh <<< 'diskutil list'",
        "d=diskutil; $d eraseDisk rush-no-such-disk",
        "d=diskutil; $d $(echo eraseDisk)",
        "a=(1 2); d=diskutil; v=list; $d $v",
    ]);
}

/// The common forms, in the shapes that agents write.
#[test]
fn pipes_lists_and_loops_of_the_read_only_forms_run() {
    let env = Env::new("diskutil-common");
    runs(
        &env,
        &["agent", "zsh"],
        &[
            ("diskutil list | grep -c x || true", "RAN diskutil list\n"),
            (
                "diskutil info /; diskutil apfs list 2>&1 | head -50",
                "RAN diskutil info /\nRAN diskutil apfs list\n",
            ),
            (
                "for d in disk0 disk1; do diskutil info \"$d\"; done",
                "RAN diskutil info disk0\nRAN diskutil info disk1\n",
            ),
            (
                "diskutil apfs listSnapshots /System/Volumes/Data 2>/dev/null | wc -l",
                "RAN diskutil apfs listSnapshots /System/Volumes/Data\n",
            ),
            ("d=diskutil; v=list; $d $v", "RAN diskutil list\n"),
        ],
    );
}

/// `diskutil` as a word of another command is no call of it.
#[test]
fn the_word_in_an_argument_of_another_program_is_not_judged() {
    let env = Env::new("diskutil-word");
    for script in [
        "x=1; echo about diskutil in $x",
        "x=1; echo trap \"diskutil $x\"",
        "x=1; ls sh \"diskutil-notes-$x\"; true",
        "x=1; zsh -c \"echo about diskutil in $x\"",
    ] {
        for entry in ENTRIES {
            let seen = env.run(entry, script);
            assert!(
                !seen.stderr.contains("guard:"),
                "{entry}: {script}: {}",
                seen.stderr
            );
        }
    }
}

/// A wrapper that rush does not know is judged as a whole, not only by the command in it.
#[test]
fn an_unknown_wrapper_around_the_command_is_denied() {
    let env = Env::new("diskutil-wrapper");
    let snapshot = env.fx.dir.join("shell-snapshots/snapshot-zsh-1-r.sh");
    let script = format!(
        "source {} && x=1 && eval 'diskutil list' < /dev/null && pwd -P >| {}",
        snapshot.display(),
        env.fx.dir.join("cwd-out").display()
    );
    let seen = env.run("zsh", &script);
    assert_eq!(seen.code, Some(126), "{}", seen.stderr);
    assert_eq!(env.sb.stand_ins.log(), "");
}
