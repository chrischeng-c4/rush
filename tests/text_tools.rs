//! The text tools (`grep`, `sed`, `sort`, `uniq`, `cut`, `tr`, `find`, `cat -n`, `wc -w`,
//! `ls -l`, `head` and `tail` with more than one file) must behave like the real programs:
//! same standard output, same standard error and same exit status as `/bin/sh` running
//! the external commands. All scripts only read, so each test uses one directory.

mod common;
use common::{run_in, RUSH};
use std::path::PathBuf;

/// Every form, in the C locale. Some of them go to the real program (see `C_IN_PROCESS`).
const C_CASES: &[&str] = &[
    r#"cat -n g.txt f.txt"#,
    r#"cat -n empty.txt g.txt"#,
    r#"head -n 1 f.txt g.txt"#,
    r#"head -n 1 f.txt nofile g.txt"#,
    r#"tail -n 1 f.txt g.txt"#,
    r#"tail -n 1 f.txt nofile g.txt"#,
    r#"head -n 2 empty.txt g.txt"#,
    r#"wc -w f.txt"#,
    r#"wc -w f.txt g.txt"#,
    r#"wc -lw f.txt"#,
    r#"wc -wc f.txt"#,
    r#"wc -w < f.txt"#,
    r#"ls -l"#,
    r#"ls -la sub"#,
    r#"ls -l empty.txt"#,
    r#"ls -lA sub"#,
    r#"grep foo f.txt g.txt"#,
    r#"grep -n foo f.txt g.txt"#,
    r#"grep -c foo f.txt g.txt"#,
    r#"grep -l foo f.txt g.txt"#,
    r#"grep -l foo f.txt"#,
    r#"grep -o foo f.txt"#,
    r#"grep -on foo f.txt"#,
    r#"grep -o "o" f.txt g.txt"#,
    r#"grep -io foo f.txt"#,
    r#"grep -A1 foo f.txt"#,
    r#"grep -B1 foo f.txt"#,
    r#"grep -C1 delta f.txt"#,
    r#"grep -n -C1 foo f.txt"#,
    r#"grep -A 1 -n alpha f.txt g.txt"#,
    r#"grep -A1 foo f.txt g.txt"#,
    r#"grep -c -A1 foo f.txt"#,
    r#"grep -r main sub"#,
    r#"grep -r main ."#,
    r#"grep -rn main sub"#,
    r#"grep -rl main sub"#,
    r#"grep -r main"#,
    r#"grep -r foo f.txt"#,
    r#"grep -r foo link sub"#,
    r#"grep foo bin.dat"#,
    r#"grep foo bin.dat f.txt"#,
    r#"grep -c foo bin.dat"#,
    r#"grep foo sub f.txt"#,
    r#"grep foo nofile f.txt"#,
    r#"grep -q foo nofile f.txt"#,
    r#"grep "b.t" f.txt"#,
    r#"grep "fo*" g.txt f.txt"#,
    r#"grep -E "fo+|ze" f.txt"#,
    r#"grep -E "(a|e)t" f.txt"#,
    r#"grep "[[:upper:]]" f.txt"#,
    r#"grep -E "^.{5}$" f.txt"#,
    r#"grep "a\{2\}" f.txt"#,
    r#"grep -e foo -e zeta f.txt"#,
    r#"grep -h foo f.txt g.txt"#,
    r#"grep -H foo f.txt"#,
    r#"grep -m1 foo f.txt"#,
    r#"grep -w foo f.txt"#,
    r#"grep "" g.txt"#,
    r#"grep -o "x*" g.txt"#,
    r#"grep "." bad.txt"#,
    r#"grep -o "a.b" bad.txt"#,
    r#"LC_ALL=en_US.UTF-8 grep -o "a.b" bad.txt"#,
    r#"LC_ALL=en_US.UTF-8 grep -c "." bad.txt"#,
    r#"grep -A1 one g.txt"#,
    r#"grep -B1 -A1 -n two g.txt f.txt"#,
    r#"grep -vn foo g.txt"#,
    r#"grep -A1 -v foo f.txt"#,
    r#"sed -n 2,3p f.txt"#,
    r#"sed -n 2p g.txt f.txt"#,
    r#"sed -n 3p g.txt"#,
    r#"sed -n "2,\$p" g.txt"#,
    r#"sed -n "\$p" f.txt g.txt"#,
    r#"sed s/foo/X/ f.txt"#,
    r#"sed s/o/0/g g.txt"#,
    r#"sed -e s/a/A/ -e s/e/E/g f.txt"#,
    r#"sed -n -e 1p -e 3p f.txt"#,
    r#"sed "1p;2d" g.txt"#,
    r#"sed 2q f.txt"#,
    r#"sed -n 5,2p f.txt"#,
    r#"sed "s/foo/[&]/" f.txt"#,
    r#"sed -E "s/fo+|ze/<&>/g" f.txt"#,
    r#"sed -n 2p nofile f.txt"#,
    r#"sed 1d < g.txt"#,
    r#"sed "s|a|/|g" g.txt f.txt"#,
    r#"sed -n "/foo/p" f.txt"#,
    r#"sed "2,3s/a/A/" f.txt"#,
    r#"sed 0p f.txt"#,
    r#"sed "s/x*/-/g" g.txt"#,
    r#"sed -n "2,3p" empty.txt g.txt"#,
    r#"sed "s/e/E/2" g.txt"#,
    r#"sed -n "s/foo/X/p" f.txt"#,
    r#"sed "1,2d" g.txt"#,
    r#"sed -n 3,5p < f.txt"#,
    r#"sed "s/a\/b/x/" g.txt"#,
    r#"sed "s/o/\n/" g.txt"#,
    r#"sed "s/t/a\&b/" g.txt"#,
    r#"sed "\$d" g.txt"#,
    r#"find sub"#,
    r#"find sub -name "*.rs""#,
    r#"find . -type d"#,
    r#"find sub -maxdepth 1"#,
    r#"find sub/ -name "*.rs""#,
    r#"find . -maxdepth 1 -type f"#,
    r#"find sub f.txt -type f"#,
    r#"find nodir -type f"#,
    r#"find nodir sub -name x.rs"#,
    r#"find"#,
    r#"find -name x"#,
    r#"find . -name "*.txt" -type f -maxdepth 1"#,
    r#"find sub -type f -name ".*""#,
    r#"find link"#,
    r#"find . -type l"#,
    r#"find sub -maxdepth 0"#,
    r#"find ./sub//deep"#,
    r#"find sub -name deep"#,
    r#"find . -name ."#,
    r#"find sub -print"#,
    r#"find sub -iname "X.RS""#,
    r#"find sub -mindepth 2"#,
    r#"find sub -name "*.rs" -print"#,
    r#"find sub -name "[" "#,
    r#"sort f.txt"#,
    r#"sort -r f.txt"#,
    r#"sort -n n.txt"#,
    r#"sort -rn n.txt"#,
    r#"sort -u n.txt"#,
    r#"sort -nu n.txt"#,
    r#"sort g.txt f.txt"#,
    r#"sort < g.txt"#,
    r#"sort nofile"#,
    r#"sort -nr n.txt"#,
    r#"sort empty.txt"#,
    r#"uniq n.txt"#,
    r#"sort n.txt | uniq -c"#,
    r#"sort n.txt | uniq -d"#,
    r#"sort n.txt | uniq -u"#,
    r#"uniq g.txt"#,
    r#"uniq nofile"#,
    r#"uniq -c g.txt"#,
    r#"uniq < n.txt"#,
    r#"uniq -cd n.txt"#,
    r#"uniq -i n.txt"#,
    r#"cut -d: -f2 c.txt"#,
    r#"cut -d : -f 1,3 c.txt"#,
    r#"cut -f1 c.txt"#,
    r#"cut -c1-3 f.txt"#,
    r#"cut -c 2- g.txt"#,
    r#"cut -d: -f2- c.txt"#,
    r#"cut -d: -f-2 c.txt"#,
    r#"cut -d: -s -f2 c.txt"#,
    r#"cut -c3,1 g.txt"#,
    r#"cut -d: -f5 c.txt"#,
    r#"cut -d: -f1 c.txt g.txt"#,
    r#"cut -d: -f1 nofile c.txt"#,
    r#"cut -c1 < g.txt"#,
    r#"cut -b1-2 g.txt"#,
    r#"cut -d: -f3,1 c.txt"#,
    r#"cut -c1-2,2-4 f.txt"#,
    r#"cut -d" " -f2 f.txt"#,
    r#"cut -f0 c.txt"#,
    r#"cut -d:: -f1 c.txt"#,
    r#"tr a-z A-Z < f.txt"#,
    r#"tr -d o < g.txt"#,
    r#"tr "\n" " " < g.txt"#,
    r#"tr -s o < f.txt"#,
    r#"tr "[:lower:]" "[:upper:]" < g.txt"#,
    r#"tr abc x < f.txt"#,
    r#"tr -d "\n" < g.txt"#,
    r#"tr : "\t" < c.txt"#,
    r#"tr ab < g.txt"#,
    r#"tr "[:space:]" _ < g.txt"#,
    r#"tr -d "[:digit:]" < n.txt"#,
    r#"tr a-c A-Z < f.txt"#,
    r#"tr -d a-f < f.txt"#,
    r#"tr o "\\" < g.txt"#,
    r#"tr -s " " < f.txt"#,
    r#"tr abc xy < f.txt"#,
    r#"tr -cd a-z < g.txt"#,
    r#"LC_ALL=en_US.UTF-8 tr a b < bad.txt"#,
    r#"tr a b < bad.txt"#,
    r#"tr -d < g.txt"#,
    r#"tr a-z A-Z f.txt"#,
];

/// The forms of `C_CASES` that must run in the shell process.
const C_IN_PROCESS: &[&str] = &[
    r#"cat -n g.txt f.txt"#,
    r#"cat -n empty.txt g.txt"#,
    r#"head -n 1 f.txt g.txt"#,
    r#"head -n 1 f.txt nofile g.txt"#,
    r#"tail -n 1 f.txt g.txt"#,
    r#"tail -n 1 f.txt nofile g.txt"#,
    r#"head -n 2 empty.txt g.txt"#,
    r#"wc -w f.txt"#,
    r#"wc -w f.txt g.txt"#,
    r#"wc -lw f.txt"#,
    r#"wc -wc f.txt"#,
    r#"wc -w < f.txt"#,
    r#"ls -l"#,
    r#"ls -la sub"#,
    r#"ls -lA sub"#,
    r#"grep foo f.txt g.txt"#,
    r#"grep -n foo f.txt g.txt"#,
    r#"grep -c foo f.txt g.txt"#,
    r#"grep -l foo f.txt g.txt"#,
    r#"grep -l foo f.txt"#,
    r#"grep -o foo f.txt"#,
    r#"grep -on foo f.txt"#,
    r#"grep -o "o" f.txt g.txt"#,
    r#"grep -io foo f.txt"#,
    r#"grep -A1 foo f.txt"#,
    r#"grep -B1 foo f.txt"#,
    r#"grep -C1 delta f.txt"#,
    r#"grep -n -C1 foo f.txt"#,
    r#"grep -A 1 -n alpha f.txt g.txt"#,
    r#"grep -A1 foo f.txt g.txt"#,
    r#"grep -c -A1 foo f.txt"#,
    r#"grep -r main sub"#,
    r#"grep -rn main sub"#,
    r#"grep -rl main sub"#,
    r#"grep -r foo f.txt"#,
    r#"grep foo nofile f.txt"#,
    r#"grep -q foo nofile f.txt"#,
    r#"grep "b.t" f.txt"#,
    r#"grep "fo*" g.txt f.txt"#,
    r#"grep -E "fo+|ze" f.txt"#,
    r#"grep -E "(a|e)t" f.txt"#,
    r#"grep "[[:upper:]]" f.txt"#,
    r#"grep -E "^.{5}$" f.txt"#,
    r#"grep -e foo -e zeta f.txt"#,
    r#"grep -h foo f.txt g.txt"#,
    r#"grep -H foo f.txt"#,
    r#"grep "." bad.txt"#,
    r#"grep -o "a.b" bad.txt"#,
    r#"grep -A1 one g.txt"#,
    r#"grep -B1 -A1 -n two g.txt f.txt"#,
    r#"grep -vn foo g.txt"#,
    r#"grep -A1 -v foo f.txt"#,
    r#"sed -n 2,3p f.txt"#,
    r#"sed -n 2p g.txt f.txt"#,
    r#"sed -n 3p g.txt"#,
    r#"sed -n "2,\$p" g.txt"#,
    r#"sed -n "\$p" f.txt g.txt"#,
    r#"sed s/foo/X/ f.txt"#,
    r#"sed s/o/0/g g.txt"#,
    r#"sed -e s/a/A/ -e s/e/E/g f.txt"#,
    r#"sed -n -e 1p -e 3p f.txt"#,
    r#"sed "1p;2d" g.txt"#,
    r#"sed 2q f.txt"#,
    r#"sed -n 5,2p f.txt"#,
    r#"sed "s/foo/[&]/" f.txt"#,
    r#"sed -E "s/fo+|ze/<&>/g" f.txt"#,
    r#"sed -n 2p nofile f.txt"#,
    r#"sed 1d < g.txt"#,
    r#"sed "s|a|/|g" g.txt f.txt"#,
    r#"sed -n "/foo/p" f.txt"#,
    r#"sed "2,3s/a/A/" f.txt"#,
    r#"sed -n "2,3p" empty.txt g.txt"#,
    r#"sed -n "s/foo/X/p" f.txt"#,
    r#"sed "1,2d" g.txt"#,
    r#"sed -n 3,5p < f.txt"#,
    r#"sed "s/a\/b/x/" g.txt"#,
    r#"sed "s/t/a\&b/" g.txt"#,
    r#"sed "\$d" g.txt"#,
    r#"find sub"#,
    r#"find sub -name "*.rs""#,
    r#"find . -type d"#,
    r#"find sub -maxdepth 1"#,
    r#"find sub/ -name "*.rs""#,
    r#"find . -maxdepth 1 -type f"#,
    r#"find sub f.txt -type f"#,
    r#"find nodir -type f"#,
    r#"find nodir sub -name x.rs"#,
    r#"find . -name "*.txt" -type f -maxdepth 1"#,
    r#"find sub -type f -name ".*""#,
    r#"find link"#,
    r#"find . -type l"#,
    r#"find sub -maxdepth 0"#,
    r#"find ./sub//deep"#,
    r#"find sub -name deep"#,
    r#"find . -name ."#,
    r#"find sub -print"#,
    r#"find sub -iname "X.RS""#,
    r#"find sub -mindepth 2"#,
    r#"find sub -name "*.rs" -print"#,
    r#"find sub -name "[" "#,
    r#"sort f.txt"#,
    r#"sort -r f.txt"#,
    r#"sort -n n.txt"#,
    r#"sort -rn n.txt"#,
    r#"sort -u n.txt"#,
    r#"sort -nu n.txt"#,
    r#"sort g.txt f.txt"#,
    r#"sort < g.txt"#,
    r#"sort -nr n.txt"#,
    r#"sort empty.txt"#,
    r#"uniq n.txt"#,
    r#"sort n.txt | uniq -c"#,
    r#"sort n.txt | uniq -d"#,
    r#"sort n.txt | uniq -u"#,
    r#"uniq g.txt"#,
    r#"uniq nofile"#,
    r#"uniq -c g.txt"#,
    r#"uniq < n.txt"#,
    r#"uniq -cd n.txt"#,
    r#"cut -d: -f2 c.txt"#,
    r#"cut -d : -f 1,3 c.txt"#,
    r#"cut -f1 c.txt"#,
    r#"cut -c1-3 f.txt"#,
    r#"cut -c 2- g.txt"#,
    r#"cut -d: -f2- c.txt"#,
    r#"cut -d: -f-2 c.txt"#,
    r#"cut -d: -s -f2 c.txt"#,
    r#"cut -c3,1 g.txt"#,
    r#"cut -d: -f5 c.txt"#,
    r#"cut -d: -f1 c.txt g.txt"#,
    r#"cut -d: -f1 nofile c.txt"#,
    r#"cut -c1 < g.txt"#,
    r#"cut -b1-2 g.txt"#,
    r#"cut -d: -f3,1 c.txt"#,
    r#"cut -c1-2,2-4 f.txt"#,
    r#"cut -d" " -f2 f.txt"#,
    r#"tr a-z A-Z < f.txt"#,
    r#"tr -d o < g.txt"#,
    r#"tr "\n" " " < g.txt"#,
    r#"tr -s o < f.txt"#,
    r#"tr "[:lower:]" "[:upper:]" < g.txt"#,
    r#"tr abc x < f.txt"#,
    r#"tr -d "\n" < g.txt"#,
    r#"tr : "\t" < c.txt"#,
    r#"tr "[:space:]" _ < g.txt"#,
    r#"tr -d "[:digit:]" < n.txt"#,
    r#"tr a-c A-Z < f.txt"#,
    r#"tr -d a-f < f.txt"#,
    r#"tr -s " " < f.txt"#,
    r#"tr abc xy < f.txt"#,
    r#"tr a b < bad.txt"#,
];

/// Forms in the `en_US.UTF-8` locale.
const UTF8_CASES: &[&str] = &[
    r#"ls -l"#,
    r#"ls -la sub"#,
    r#"ls -lA sub"#,
    r#"ls -al"#,
    r#"ls -l sub/deep"#,
    r#"grep foo bad.txt"#,
    r#"grep -c foo bad.txt"#,
    r#"grep -c "fo*" u.txt"#,
    r#"grep -o "w.rld" u.txt"#,
    r#"grep -E "h.llo|Zz" u.txt"#,
    r#"grep -c "[^a]llo" u.txt"#,
    r#"grep -i "ZZ" u.txt f.txt"#,
    r#"grep -rn foo ."#,
    r#"grep -n "é" u.txt"#,
    r#"cat u.txt | grep -o "h.l""#,
    r#"cat u.txt | grep -c "^.....$""#,
    r#"sed -n 2p u.txt"#,
    r#"sed "s/h.llo/X/" u.txt"#,
    r#"sed "s/foo/[&]/g" u.txt f.txt"#,
    r#"sed -n "/w.rld/p" u.txt"#,
    r#"sed "s/o/0/" bad.txt"#,
    r#"sed -n 1p bad.txt"#,
    r#"sort u.txt"#,
    r#"sort -r u.txt"#,
    r#"sort -u u.txt f.txt"#,
    r#"sort f.txt n.txt"#,
    r#"sort -n n.txt"#,
    r#"sort -rn n.txt"#,
    r#"sort bad.txt"#,
    r#"printf "1,000\n999\n1.5\n12,5\n,7\n1,,2\n-1,000\n" | sort -n"#,
    r#"printf "b\na\nB\n_\nA\n" | sort"#,
    r#"cat u.txt | sort"#,
    r#"cat bad.txt | sort"#,
    r#"uniq u.txt"#,
    r#"sort u.txt | uniq -c"#,
    r#"cut -c1-2 u.txt"#,
    r#"cut -c2- u.txt f.txt"#,
    r#"cut -c1-3 bad.txt"#,
    r#"cut -b1-2 u.txt"#,
    r#"cut -d" " -f2 u.txt"#,
    r#"cat u.txt | cut -c 2"#,
    r#"tr a-z A-Z < u.txt"#,
    r#"tr a-z A-Z < f.txt"#,
    r#"tr -d o < u.txt"#,
    r#"tr -s l < u.txt"#,
    r#"tr "[:lower:]" "[:upper:]" < u.txt"#,
    r#"tr "\n" " " < u.txt"#,
    r#"tr a b < bad.txt"#,
    r#"tr e x < u.txt"#,
    r#"wc -w f.txt"#,
    r#"wc -w u.txt"#,
    r#"wc -w f.txt g.txt"#,
    r#"wc -lw f.txt"#,
    r#"wc -w < f.txt"#,
    r#"find . -name "*.txt""#,
    r#"find . -name "?.txt""#,
    r#"find sub -type f"#,
    r#"cat -n u.txt"#,
    r#"head -n 1 u.txt f.txt"#,
    r#"tail -n 1 u.txt f.txt"#,
    r#"printf "1,000\n999\n1.5\n" | sort -n"#,
    r#"printf "b\0a\na\n" | sort"#,
    r#"cat bad.txt | sort"#,
    r#"cut -c1-3 bad.txt"#,
    r#"cut -c1-3 u.txt nofile f.txt"#,
    r#"sort -n n.txt"#,
    r#"sort -n c.txt n.txt"#,
    r#"cat bad.txt | cut -c1-3"#,
    r#"cat n.txt | sort -u"#,
];

/// The forms of `UTF8_CASES` that must run in the shell process.
const UTF8_IN_PROCESS: &[&str] = &[
    r#"ls -l"#,
    r#"ls -la sub"#,
    r#"ls -lA sub"#,
    r#"ls -al"#,
    r#"ls -l sub/deep"#,
    r#"grep -c "fo*" u.txt"#,
    r#"grep -o "w.rld" u.txt"#,
    r#"grep -E "h.llo|Zz" u.txt"#,
    r#"grep -c "[^a]llo" u.txt"#,
    r#"grep -i "ZZ" u.txt f.txt"#,
    r#"grep -n "é" u.txt"#,
    r#"cat u.txt | grep -o "h.l""#,
    r#"cat u.txt | grep -c "^.....$""#,
    r#"sed -n 2p u.txt"#,
    r#"sed "s/h.llo/X/" u.txt"#,
    r#"sed "s/foo/[&]/g" u.txt f.txt"#,
    r#"sed -n "/w.rld/p" u.txt"#,
    r#"sed "s/o/0/" bad.txt"#,
    r#"sed -n 1p bad.txt"#,
    r#"sort u.txt"#,
    r#"sort -r u.txt"#,
    r#"sort -u u.txt f.txt"#,
    r#"sort f.txt n.txt"#,
    r#"sort -n n.txt"#,
    r#"sort -rn n.txt"#,
    r#"printf "b\na\nB\n_\nA\n" | sort"#,
    r#"cat u.txt | sort"#,
    r#"cat bad.txt | sort"#,
    r#"uniq u.txt"#,
    r#"sort u.txt | uniq -c"#,
    r#"cut -c1-2 u.txt"#,
    r#"cut -c2- u.txt f.txt"#,
    r#"cut -b1-2 u.txt"#,
    r#"cut -d" " -f2 u.txt"#,
    r#"cat u.txt | cut -c 2"#,
    r#"tr a-z A-Z < u.txt"#,
    r#"tr a-z A-Z < f.txt"#,
    r#"tr -d o < u.txt"#,
    r#"tr -s l < u.txt"#,
    r#"tr "\n" " " < u.txt"#,
    r#"tr a b < bad.txt"#,
    r#"tr e x < u.txt"#,
    r#"wc -w f.txt"#,
    r#"wc -w f.txt g.txt"#,
    r#"wc -lw f.txt"#,
    r#"find . -name "*.txt""#,
    r#"find . -name "?.txt""#,
    r#"find sub -type f"#,
    r#"cat -n u.txt"#,
    r#"head -n 1 u.txt f.txt"#,
    r#"tail -n 1 u.txt f.txt"#,
    r#"printf "b\0a\na\n" | sort"#,
    r#"cat bad.txt | sort"#,
    r#"cut -c1-3 u.txt nofile f.txt"#,
    r#"sort -n n.txt"#,
    r#"sort -n c.txt n.txt"#,
    r#"cat bad.txt | cut -c1-3"#,
    r#"cat n.txt | sort -u"#,
];

/// The second path is a parent of its own for the directory: `ls -al` prints `..`, and
/// the temporary directory changes while other tests run.
struct Dir(PathBuf, PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let parent = std::env::temp_dir().join(format!("rush-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&parent);
        let dir = parent.join("d");
        std::fs::create_dir_all(dir.join("sub/deep")).unwrap();
        let w = |p: &str, data: &[u8]| std::fs::write(dir.join(p), data).unwrap();
        w(
            "f.txt",
            b"alpha\nbeta foo\ngamma\nFoo delta\nepsilon foo bar\nzeta\n",
        );
        w("g.txt", b"one\ntwo\nthree");
        w("empty.txt", b"");
        w("sub/x.rs", b"fn main() {}\n");
        w("sub/y.rs", b"// y\n");
        w("sub/.hidden", b"h\n");
        w("sub/deep/z.txt", b"z main\n");
        w("bin.dat", b"foo\x00bar\nfoo\n");
        w("bad.txt", b"a\xffb foo\nok\n");
        w("n.txt", b"10\n9\n-3\n2.5\nabc\n 7\n10\n");
        w("c.txt", b"a:b:c\nnodelim\nx:y\n");
        w(
            "u.txt",
            "h\u{e9}llo w\u{f6}rld\n\u{4e2d}\u{6587} foo\nZz \u{e9}\u{c9}\n_x\nB\nb\na\n"
                .as_bytes(),
        );
        std::os::unix::fs::symlink("f.txt", dir.join("link")).unwrap();
        Dir(dir, parent)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

fn compare(name: &str, cases: &[&str], locale: &str) {
    let d = Dir::new(name);
    let env = [("LC_ALL", locale)];
    let mut failures = Vec::new();
    for s in cases {
        let a = run_in(&d.0, RUSH, &["-c", s], Some("in1\nin2\n"), &env);
        let b = run_in(&d.0, "/bin/sh", &["-c", s], Some("in1\nin2\n"), &env);
        if a.stdout != b.stdout || a.stderr != b.stderr || a.code != b.code {
            failures.push(format!(
                "script: {s}\n  rush: code={} stdout={:?} stderr={:?}\n  sh:   code={} stdout={:?} stderr={:?}",
                a.code, a.stdout, a.stderr, b.code, b.stdout, b.stderr
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} scripts differ:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

fn in_process(name: &str, cases: &[&str], locale: &str) {
    let d = Dir::new(name);
    let env = [("LC_ALL", locale), ("RUSH_TOOL_STRICT", "1")];
    let mut failures = Vec::new();
    for s in cases {
        let a = run_in(&d.0, RUSH, &["-c", s], Some("in1\nin2\n"), &env);
        if a.stderr.contains("not an in-process form") {
            failures.push(format!("script: {s}\n  stderr={:?}", a.stderr));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} scripts start a program:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
}

#[test]
fn text_tools_match_external_programs() {
    compare("text-c", C_CASES, "C");
}

#[test]
fn text_tools_match_external_programs_in_utf8() {
    compare("text-u", UTF8_CASES, "en_US.UTF-8");
}

#[test]
fn text_tools_run_in_the_process() {
    for s in C_IN_PROCESS {
        assert!(C_CASES.contains(s), "not in C_CASES: {s}");
    }
    in_process("text-ci", C_IN_PROCESS, "C");
}

#[test]
fn text_tools_run_in_the_process_in_utf8() {
    for s in UTF8_IN_PROCESS {
        assert!(UTF8_CASES.contains(s), "not in UTF8_CASES: {s}");
    }
    in_process("text-ui", UTF8_IN_PROCESS, "en_US.UTF-8");
}

#[test]
fn a_changed_locale_in_the_script_goes_to_the_real_program() {
    // the tools read the locale of the process: a value set in the script is not seen
    let d = Dir::new("text-env");
    for s in [
        "export LC_ALL=en_US.UTF-8; sort u.txt",
        "LC_ALL=en_US.UTF-8 sort u.txt",
        "LC_ALL=en_US.UTF-8; export LC_ALL; cut -c1 u.txt",
    ] {
        let a = run_in(&d.0, RUSH, &["-c", s], None, &[("RUSH_TOOL_STRICT", "1")]);
        let b = run_in(&d.0, "/bin/sh", &["-c", s], None, &[]);
        assert_eq!(
            (a.stdout, a.stderr, a.code),
            (b.stdout, b.stderr, b.code),
            "script: {s}"
        );
    }
}
