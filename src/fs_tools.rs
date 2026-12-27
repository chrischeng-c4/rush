//! In-process file and system state tools (Issue 007):
//! - Read-only: `diff`, `du`, `df`, `pgrep`
//! - Safe writes: `rm`, `mv`, `chmod`
//!
//! Each tool accepts only a narrow, proven subset of arguments and returns `None`
//! before reading/writing anything on unsupported flags, directory operands where
//! excluded, binary files, or overwrite cases so the shell falls back transparently
//! to the system binary.

use crate::raw;
use crate::sys::{self, Io};
use crate::text::{self, Locale};
use crate::tools::{is_dir, is_reg, msg, msg_text, open_read, stat};
#[cfg(target_os = "macos")]
use std::collections::HashMap;
use std::collections::HashSet;
use std::ffi::CStr;
#[cfg(target_os = "macos")]
use std::ffi::CString;

// ============================================================================
// Common helpers
// ============================================================================

fn lstat_path(path: &str) -> Result<libc::stat, i32> {
    lstat_c(&sys::plain(path))
}

fn lstat_c(c: &CStr) -> Result<libc::stat, i32> {
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::lstat(c.as_ptr(), &mut st) == 0 {
            Ok(st)
        } else {
            Err(sys::errno())
        }
    }
}

fn fstat_fd(fd: i32) -> Option<libc::stat> {
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::fstat(fd, &mut st) == 0 {
            Some(st)
        } else {
            None
        }
    }
}

// ============================================================================
// diff (normal and unified -u / -uN / -U N on two regular text files)
// ============================================================================

const DIFF_MAX_BYTES: i64 = 4 << 20;
const DIFF_MAX_LINES: usize = 20_000;
const DIFF_MAX_D: usize = 4_096;

#[derive(Clone, Copy)]
enum DiffFormat {
    Normal,
    Unified(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Line<'a> {
    bytes: &'a [u8],
    has_nl: bool,
}

fn split_lines(data: &[u8]) -> Vec<Line<'_>> {
    if data.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut start = 0;
    for (i, &b) in data.iter().enumerate() {
        if b == b'\n' {
            lines.push(Line {
                bytes: &data[start..i],
                has_nl: true,
            });
            start = i + 1;
        }
    }
    if start < data.len() {
        lines.push(Line {
            bytes: &data[start..],
            has_nl: false,
        });
    }
    lines
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edit {
    Eq(usize, usize), // (a_idx, b_idx)
    Del(usize),       // a_idx
    Ins(usize),       // b_idx
}

/// Myers O((N+M)D) shortest edit script with bounded D.
/// Returns `None` if edit distance exceeds `DIFF_MAX_D`.
fn myers_diff(a: &[Line<'_>], b: &[Line<'_>]) -> Option<Vec<Edit>> {
    let n = a.len();
    let m = b.len();

    // Trim common prefix and suffix first.
    let mut prefix = 0;
    while prefix < n && prefix < m && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix < (n - prefix) && suffix < (m - prefix) && a[n - 1 - suffix] == b[m - 1 - suffix] {
        suffix += 1;
    }

    let mid_a = &a[prefix..n - suffix];
    let mid_b = &b[prefix..m - suffix];
    let mn = mid_a.len();
    let mm = mid_b.len();

    if mn + mm > DIFF_MAX_LINES {
        return None;
    }

    let mut edits = Vec::with_capacity(n + m);
    for i in 0..prefix {
        edits.push(Edit::Eq(i, i));
    }

    if mn == 0 {
        for j in 0..mm {
            edits.push(Edit::Ins(prefix + j));
        }
    } else if mm == 0 {
        for i in 0..mn {
            edits.push(Edit::Del(prefix + i));
        }
    } else {
        let max_d = (mn + mm).min(DIFF_MAX_D);
        let offset = max_d as isize;
        let width = 2 * max_d + 1;
        let mut v = vec![0usize; width];
        let mut trace: Vec<Vec<usize>> = Vec::new();
        let mut found_d = None;

        'search: for d in 0..=max_d {
            let di = d as isize;
            trace.push(v.clone());
            let mut k = -di;
            while k <= di {
                let idx = (k + offset) as usize;
                let mut x = if k == -di || (k != di && v[idx - 1] < v[idx + 1]) {
                    v[idx + 1]
                } else {
                    v[idx - 1] + 1
                };
                let mut y = (x as isize - k) as usize;
                while x < mn && y < mm && mid_a[x] == mid_b[y] {
                    x += 1;
                    y += 1;
                }
                v[idx] = x;
                if x >= mn && y >= mm {
                    found_d = Some(d);
                    break 'search;
                }
                k += 2;
            }
        }

        let d_final = found_d?;
        let mut mid_rev: Vec<Edit> = Vec::with_capacity(mn + mm);
        let mut x = mn;
        let mut y = mm;

        for d in (1..=d_final).rev() {
            let di = d as isize;
            let prev_v = &trace[d];
            let k = x as isize - y as isize;
            let idx = (k + offset) as usize;
            let prev_k = if k == -di || (k != di && prev_v[idx - 1] < prev_v[idx + 1]) {
                k + 1
            } else {
                k - 1
            };
            let prev_x = prev_v[(prev_k + offset) as usize];
            let prev_y = (prev_x as isize - prev_k) as usize;

            while x > prev_x && y > prev_y {
                x -= 1;
                y -= 1;
                mid_rev.push(Edit::Eq(prefix + x, prefix + y));
            }
            if x == prev_x {
                y -= 1;
                mid_rev.push(Edit::Ins(prefix + y));
            } else {
                x -= 1;
                mid_rev.push(Edit::Del(prefix + x));
            }
        }
        while x > 0 && y > 0 {
            x -= 1;
            y -= 1;
            mid_rev.push(Edit::Eq(prefix + x, prefix + y));
        }
        mid_rev.reverse();
        edits.extend(mid_rev);
    }

    for k in 0..suffix {
        edits.push(Edit::Eq(n - suffix + k, m - suffix + k));
    }
    Some(edits)
}

fn fmt_mtime(secs: libc::time_t) -> String {
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&secs, &mut tm);
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec
        )
    }
}

fn write_diff_line(io: &mut Io, prefix: &[u8], line: Line<'_>) {
    io.write(prefix);
    io.write(line.bytes);
    io.write(b"\n");
    if !line.has_nl {
        io.write(b"\\ No newline at end of file\n");
    }
}

fn fmt_normal_range(start_1based: usize, count: usize) -> String {
    if count <= 1 {
        format!("{start_1based}")
    } else {
        format!("{},{}", start_1based, start_1based + count - 1)
    }
}

fn emit_normal_diff(a: &[Line<'_>], b: &[Line<'_>], edits: &[Edit], io: &mut Io) {
    let mut i = 0;
    let mut a_pos = 0usize; // 0-based count of lines seen in a
    let mut b_pos = 0usize; // 0-based count of lines seen in b

    while i < edits.len() {
        if let Edit::Eq(_, _) = edits[i] {
            a_pos += 1;
            b_pos += 1;
            i += 1;
            continue;
        }
        let mut dels = Vec::new();
        let mut ins = Vec::new();
        let a_start = a_pos;
        let b_start = b_pos;
        while i < edits.len() {
            match edits[i] {
                Edit::Del(ai) => {
                    dels.push(ai);
                    a_pos += 1;
                    i += 1;
                }
                Edit::Ins(bi) => {
                    ins.push(bi);
                    b_pos += 1;
                    i += 1;
                }
                Edit::Eq(_, _) => break,
            }
        }
        if dels.is_empty() {
            io.str(&format!(
                "{}a{}\n",
                a_start,
                fmt_normal_range(b_start + 1, ins.len())
            ));
            for bi in ins {
                write_diff_line(io, b"> ", b[bi]);
            }
        } else if ins.is_empty() {
            io.str(&format!(
                "{}d{}\n",
                fmt_normal_range(a_start + 1, dels.len()),
                b_start
            ));
            for ai in dels {
                write_diff_line(io, b"< ", a[ai]);
            }
        } else {
            io.str(&format!(
                "{}c{}\n",
                fmt_normal_range(a_start + 1, dels.len()),
                fmt_normal_range(b_start + 1, ins.len())
            ));
            for ai in dels {
                write_diff_line(io, b"< ", a[ai]);
            }
            io.str("---\n");
            for bi in ins {
                write_diff_line(io, b"> ", b[bi]);
            }
        }
    }
}

fn fmt_unified_range(start_0based: usize, count: usize) -> String {
    if count == 0 {
        format!("{start_0based},0")
    } else if count == 1 {
        format!("{}", start_0based + 1)
    } else {
        format!("{},{}", start_0based + 1, count)
    }
}

struct DiffSide<'a> {
    name: &'a str,
    mtime: libc::time_t,
    lines: &'a [Line<'a>],
}

fn emit_unified_diff(
    left: &DiffSide<'_>,
    right: &DiffSide<'_>,
    edits: &[Edit],
    ctx: usize,
    io: &mut Io,
) {
    let a = left.lines;
    let b = right.lines;
    // Collect change ranges as (edit_start, edit_end) indices into `edits`.
    let mut blocks: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < edits.len() {
        if matches!(edits[i], Edit::Eq(_, _)) {
            i += 1;
            continue;
        }
        let start = i;
        while i < edits.len() && !matches!(edits[i], Edit::Eq(_, _)) {
            i += 1;
        }
        blocks.push((start, i));
    }
    if blocks.is_empty() {
        return;
    }

    io.str(&format!("--- {}\t{}\n", left.name, fmt_mtime(left.mtime)));
    io.str(&format!("+++ {}\t{}\n", right.name, fmt_mtime(right.mtime)));

    // Precompute (a_pos_before, b_pos_before) for every edit index.
    let mut a_before = Vec::with_capacity(edits.len() + 1);
    let mut b_before = Vec::with_capacity(edits.len() + 1);
    let (mut ap, mut bp) = (0usize, 0usize);
    for &e in edits {
        a_before.push(ap);
        b_before.push(bp);
        match e {
            Edit::Eq(_, _) => {
                ap += 1;
                bp += 1;
            }
            Edit::Del(_) => ap += 1,
            Edit::Ins(_) => bp += 1,
        }
    }
    a_before.push(ap);
    b_before.push(bp);

    // Group adjacent blocks into hunks when separated by <= 2 * ctx equal edits.
    let mut bi = 0;
    while bi < blocks.len() {
        let hunk_first = blocks[bi].0;
        let mut hunk_last = blocks[bi].1;
        while bi + 1 < blocks.len() && blocks[bi + 1].0 - hunk_last <= 2 * ctx {
            bi += 1;
            hunk_last = blocks[bi].1;
        }
        bi += 1;

        let e_start = hunk_first.saturating_sub(ctx);
        let e_end = (hunk_last + ctx).min(edits.len());

        let a_start = a_before[e_start];
        let b_start = b_before[e_start];
        let a_count = a_before[e_end] - a_start;
        let b_count = b_before[e_end] - b_start;

        io.str(&format!(
            "@@ -{} +{} @@\n",
            fmt_unified_range(a_start, a_count),
            fmt_unified_range(b_start, b_count)
        ));

        // Within each change group, emit deletions before insertions (standard unified diff order).
        let mut k = e_start;
        while k < e_end {
            if let Edit::Eq(ai, _) = edits[k] {
                write_diff_line(io, b" ", a[ai]);
                k += 1;
                continue;
            }
            let group_start = k;
            while k < e_end && !matches!(edits[k], Edit::Eq(_, _)) {
                k += 1;
            }
            for &e in &edits[group_start..k] {
                if let Edit::Del(ai) = e {
                    write_diff_line(io, b"-", a[ai]);
                }
            }
            for &e in &edits[group_start..k] {
                if let Edit::Ins(bi_idx) = e {
                    write_diff_line(io, b"+", b[bi_idx]);
                }
            }
        }
    }
}

pub fn diff(args: &[String], io: &mut Io) -> Option<i32> {
    let mut fmt = DiffFormat::Normal;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            break;
        }
        if !a.starts_with('-') || a == "-" {
            break;
        }
        if a == "-u" {
            fmt = DiffFormat::Unified(3);
            i += 1;
        } else if let Some(rest) = a.strip_prefix("-u") {
            if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let n: usize = rest.parse().ok()?;
            fmt = DiffFormat::Unified(n);
            i += 1;
        } else if a == "-U" {
            let val = args.get(i + 1)?;
            if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let n: usize = val.parse().ok()?;
            fmt = DiffFormat::Unified(n);
            i += 2;
        } else {
            let rest = a.strip_prefix("-U")?;
            if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let n: usize = rest.parse().ok()?;
            fmt = DiffFormat::Unified(n);
            i += 1;
        }
    }

    let files = &args[i..];
    if files.len() != 2 || files[0] == "-" || files[1] == "-" {
        return None;
    }
    let file1 = &files[0];
    let file2 = &files[1];

    // Reject directories, FIFOs, devices, or oversized files before opening/printing.
    for f in [file1, file2] {
        if let Some(st) = stat(f) {
            if !is_reg(&st) || st.st_size > DIFF_MAX_BYTES {
                return None;
            }
        }
    }

    let fd1 = match open_read(file1) {
        Ok(fd) => fd,
        Err(e) => {
            msg(io, &format!("diff: {file1}: {}", sys::strerror(e)));
            return Some(2);
        }
    };
    let fd2 = match open_read(file2) {
        Ok(fd) => fd,
        Err(e) => {
            sys::close(fd1);
            msg(io, &format!("diff: {file2}: {}", sys::strerror(e)));
            return Some(2);
        }
    };

    let (st1, st2) = match (fstat_fd(fd1), fstat_fd(fd2)) {
        (Some(s1), Some(s2))
            if is_reg(&s1)
                && is_reg(&s2)
                && s1.st_size <= DIFF_MAX_BYTES
                && s2.st_size <= DIFF_MAX_BYTES =>
        {
            (s1, s2)
        }
        _ => {
            sys::close(fd1);
            sys::close(fd2);
            return None;
        }
    };

    let data1 = sys::read_all(fd1);
    let data2 = sys::read_all(fd2);
    sys::close(fd1);
    sys::close(fd2);

    // Binary file fallback before emitting any output.
    if data1.contains(&0) || data2.contains(&0) {
        return None;
    }

    if data1 == data2 {
        return Some(0);
    }

    let lines1 = split_lines(&data1);
    let lines2 = split_lines(&data2);
    let edits = myers_diff(&lines1, &lines2)?;

    match fmt {
        DiffFormat::Normal => emit_normal_diff(&lines1, &lines2, &edits, io),
        DiffFormat::Unified(ctx) => {
            let left = DiffSide {
                name: file1,
                mtime: st1.st_mtime,
                lines: &lines1,
            };
            let right = DiffSide {
                name: file2,
                mtime: st2.st_mtime,
                lines: &lines2,
            };
            emit_unified_diff(&left, &right, &edits, ctx, io);
        }
    }
    Some(1)
}

// ============================================================================
// du (-sk [path...])
// ============================================================================

fn du_walk_dir(
    path: &str,
    seen: &mut HashSet<(u64, u64)>,
    io: &mut Io,
    exit_code: &mut i32,
) -> Option<u64> {
    let cpath = sys::plain(path);
    let dp = unsafe { libc::opendir(cpath.as_ptr()) };
    if dp.is_null() {
        msg(io, &format!("du: {path}: {}", sys::strerror(sys::errno())));
        *exit_code = 1;
        return None;
    }

    let mut total_512 = 0u64;
    let base = path.trim_end_matches('/');

    loop {
        let ent = unsafe { libc::readdir(dp) };
        if ent.is_null() {
            break;
        }
        let name = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) }.to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        let name_str = String::from_utf8_lossy(name);
        let child = if base.is_empty() {
            format!("/{name_str}")
        } else {
            format!("{base}/{name_str}")
        };
        let st = match lstat_path(&child) {
            Ok(s) => s,
            Err(e) => {
                msg(io, &format!("du: {child}: {}", sys::strerror(e)));
                *exit_code = 1;
                continue;
            }
        };
        if is_dir(&st) {
            total_512 += st.st_blocks.max(0) as u64;
            if let Some(sub) = du_walk_dir(&child, seen, io, exit_code) {
                total_512 += sub;
            }
        } else {
            if st.st_nlink > 1 && !seen.insert((st.st_dev as u64, st.st_ino)) {
                continue;
            }
            total_512 += st.st_blocks.max(0) as u64;
        }
    }

    unsafe {
        libc::closedir(dp);
    }
    Some(total_512)
}

pub fn du(args: &[String], io: &mut Io) -> Option<i32> {
    let mut flag_s = false;
    let mut flag_k = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            break;
        }
        if !a.starts_with('-') || a == "-" {
            break;
        }
        for b in a[1..].bytes() {
            match b {
                b's' => flag_s = true,
                b'k' => flag_k = true,
                _ => return None,
            }
        }
        i += 1;
    }
    if !flag_s || !flag_k {
        return None;
    }

    let default_paths = [String::from(".")];
    let paths: &[String] = if i < args.len() {
        &args[i..]
    } else {
        &default_paths
    };

    // macOS du (via libxo) transliterates non-ASCII path bytes to `?` in C locale;
    // fall back to /usr/bin/du before emitting any output for exact locale parity.
    let loc = text::locale("LC_CTYPE");
    if loc == Locale::Other || (loc == Locale::C && paths.iter().any(|p| !p.is_ascii())) {
        return None;
    }

    let mut seen: HashSet<(u64, u64)> = HashSet::new();
    let mut exit_code = 0;

    for p in paths {
        let st = match lstat_path(p) {
            Ok(s) => s,
            Err(e) => {
                msg(io, &format!("du: {p}: {}", sys::strerror(e)));
                exit_code = 1;
                continue;
            }
        };
        if is_dir(&st) {
            if let Some(sub_512) = du_walk_dir(p, &mut seen, io, &mut exit_code) {
                let total_512 = st.st_blocks.max(0) as u64 + sub_512;
                let kb = total_512.div_ceil(2);
                io.str(&format!("{kb}\t{p}\n"));
            }
        } else {
            if st.st_nlink > 1 && !seen.insert((st.st_dev as u64, st.st_ino)) {
                continue;
            }
            let kb = (st.st_blocks.max(0) as u64).div_ceil(2);
            io.str(&format!("{kb}\t{p}\n"));
        }
    }

    Some(exit_code)
}

// ============================================================================
// df (-k [path...])
// ============================================================================

#[cfg(target_os = "macos")]
fn apfs_volume_space_used(mount_point: &CStr) -> Option<u64> {
    #[repr(C)]
    struct AttrList {
        bitmapcount: u16,
        reserved: u16,
        commonattr: u32,
        volattr: u32,
        dirattr: u32,
        fileattr: u32,
        forkattr: u32,
    }
    #[repr(C, packed)]
    struct SpaceUsedBuf {
        length: u32,
        space_used: u64,
    }

    const ATTR_BIT_MAP_COUNT: u16 = 5;
    const ATTR_VOL_INFO: u32 = 0x8000_0000;
    const ATTR_VOL_SPACEUSED: u32 = 0x0080_0000;
    const FSOPT_NOFOLLOW: u64 = 0x0000_0001;

    extern "C" {
        fn getattrlist(
            path: *const libc::c_char,
            attrlist: *mut AttrList,
            attrbuf: *mut libc::c_void,
            attrbufsize: libc::size_t,
            options: libc::c_ulong,
        ) -> libc::c_int;
    }

    let mut al = AttrList {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: ATTR_VOL_INFO | ATTR_VOL_SPACEUSED,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut buf = SpaceUsedBuf {
        length: 0,
        space_used: 0,
    };
    let rc = unsafe {
        getattrlist(
            mount_point.as_ptr(),
            &mut al,
            &mut buf as *mut SpaceUsedBuf as *mut libc::c_void,
            std::mem::size_of::<SpaceUsedBuf>(),
            FSOPT_NOFOLLOW as libc::c_ulong,
        )
    };
    if rc == 0 && buf.length as usize >= std::mem::size_of::<SpaceUsedBuf>() {
        Some(buf.space_used)
    } else {
        None
    }
}

#[cfg(target_os = "macos")]
fn decimal_len(mut n: u64) -> usize {
    if n == 0 {
        return 1;
    }
    let mut d = 0;
    while n > 0 {
        n /= 10;
        d += 1;
    }
    d
}

#[cfg(target_os = "macos")]
pub fn df(args: &[String], io: &mut Io) -> Option<i32> {
    let mut flag_k = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            break;
        }
        if !a.starts_with('-') || a == "-" {
            break;
        }
        if a == "-k" {
            flag_k = true;
            i += 1;
        } else {
            return None;
        }
    }
    if !flag_k {
        return None;
    }

    let paths = &args[i..];
    let mut stats: Vec<libc::statfs> = Vec::new();
    let mut exit_code = 0;

    if paths.is_empty() {
        let mut mntbuf: *mut libc::statfs = std::ptr::null_mut();
        let count = unsafe { libc::getmntinfo(&mut mntbuf, libc::MNT_WAIT) };
        if count <= 0 || mntbuf.is_null() {
            return None;
        }
        let slice = unsafe { std::slice::from_raw_parts(mntbuf, count as usize) };
        stats.extend_from_slice(slice);
    } else {
        for p in paths {
            let c = sys::plain(p);
            let mut sf: libc::statfs = unsafe { std::mem::zeroed() };
            if unsafe { libc::statfs(c.as_ptr(), &mut sf) } != 0 {
                msg(io, &format!("df: {p}: {}", sys::strerror(sys::errno())));
                exit_code = 1;
            } else {
                stats.push(sf);
            }
        }
    }

    if stats.is_empty() {
        return Some(exit_code);
    }

    struct DfRow {
        fs_name: String,
        mnt_on: String,
        total_k: u64,
        raw_used_k: u64,
        used_k: u64,
        avail_k: u64,
        cap_pct: u64,
        iused: u64,
        ifree: u64,
        ipct: Option<u64>,
    }

    let mut rows = Vec::with_capacity(stats.len());
    for sf in &stats {
        let fs_name = unsafe { CStr::from_ptr(sf.f_mntfromname.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        let mnt_cstr = unsafe { CStr::from_ptr(sf.f_mntonname.as_ptr()) };
        let mnt_on = mnt_cstr.to_string_lossy().into_owned();

        let bsize = sf.f_bsize as u128;
        let total_k = ((sf.f_blocks as u128) * bsize / 1024) as u64;
        let raw_used_k = ((sf.f_blocks.saturating_sub(sf.f_bfree) as u128) * bsize / 1024) as u64;
        let avail_k = ((sf.f_bavail as u128) * bsize / 1024) as u64;
        let used_k = apfs_volume_space_used(mnt_cstr)
            .map(|bytes| bytes / 1024)
            .unwrap_or(raw_used_k);

        let availblks = used_k as u128 + avail_k as u128;
        let cap_pct = match availblks {
            0 => 100,
            d => (used_k as u128 * 100).div_ceil(d) as u64,
        };

        let inodes = sf.f_files;
        let ifree = sf.f_ffree;
        let iused = inodes.saturating_sub(ifree);
        let ipct = if inodes == 0 {
            None
        } else {
            Some(((iused as f64) / (inodes as f64) * 100.0).round() as u64)
        };

        rows.push(DfRow {
            fs_name,
            mnt_on,
            total_k,
            raw_used_k,
            used_k,
            avail_k,
            cap_pct,
            iused,
            ifree,
            ipct,
        });
    }

    let mut w_fs = "Filesystem".len();
    let mut w_total = "1024-blocks".len();
    let mut w_used = "Used".len();
    let mut w_avail = "Available".len();
    let mut w_iused = 7usize;
    let mut w_ifree = "ifree".len();

    for r in &rows {
        w_fs = w_fs.max(r.fs_name.len());
        w_total = w_total.max(decimal_len(r.total_k));
        w_used = w_used.max(decimal_len(r.raw_used_k).max(decimal_len(r.used_k)));
        w_avail = w_avail.max(decimal_len(r.avail_k));
        w_iused = w_iused.max(decimal_len(r.iused));
        w_ifree = w_ifree.max(decimal_len(r.ifree));
    }

    let loc = text::locale("LC_CTYPE");
    if loc == Locale::Other
        || (loc == Locale::C
            && rows
                .iter()
                .any(|r| !r.fs_name.is_ascii() || !r.mnt_on.is_ascii()))
    {
        return None;
    }

    let w_iused_hdr = w_iused - 2;
    io.str(&format!(
        "{:<w_fs$} {:>w_total$} {:>w_used$} {:>w_avail$} Capacity {:>w_iused_hdr$} {:>w_ifree$} %iused  Mounted on\n",
        "Filesystem", "1024-blocks", "Used", "Available", "iused", "ifree"
    ));

    for r in &rows {
        let ipct_str = match r.ipct {
            Some(p) => format!("{p:>4}%"),
            None => "    -".to_string(),
        };
        io.str(&format!(
            "{:<w_fs$} {:>w_total$} {:>w_used$} {:>w_avail$} {:>5}% {:>w_iused$} {:>w_ifree$} {}   {}\n",
            r.fs_name, r.total_k, r.used_k, r.avail_k, r.cap_pct, r.iused, r.ifree, ipct_str, r.mnt_on
        ));
    }

    Some(exit_code)
}

#[cfg(not(target_os = "macos"))]
pub fn df(_args: &[String], _io: &mut Io) -> Option<i32> {
    None
}

// ============================================================================
// pgrep ([-xqli] <pattern>)
// ============================================================================

#[cfg(all(target_os = "macos", target_pointer_width = "64"))]
fn macos_proc_name_full(pid: i32, comm: &str) -> String {
    extern "C" {
        fn proc_name(pid: libc::c_int, buffer: *mut libc::c_void, buffersize: u32) -> libc::c_int;
        fn proc_pidpath(
            pid: libc::c_int,
            buffer: *mut libc::c_void,
            buffersize: u32,
        ) -> libc::c_int;
    }

    if comm.len() < 16 {
        return comm.to_string();
    }

    // Try proc_name first (returns up to 31 chars for accessible processes).
    let mut nbuf = [0u8; 64];
    let n = unsafe {
        proc_name(
            pid,
            nbuf.as_mut_ptr() as *mut libc::c_void,
            nbuf.len() as u32,
        )
    };
    if n > 0 {
        let s = std::str::from_utf8(&nbuf[..n as usize])
            .unwrap_or(comm)
            .trim_end_matches('\0');
        if !s.is_empty() {
            return s.to_string();
        }
    }

    // Fall back to proc_pidpath basename (works across users, including root).
    let mut pbuf = [0u8; 4096];
    let plen = unsafe {
        proc_pidpath(
            pid,
            pbuf.as_mut_ptr() as *mut libc::c_void,
            pbuf.len() as u32,
        )
    };
    if plen > 0 {
        let full = String::from_utf8_lossy(&pbuf[..plen as usize]);
        let base = full.rsplit('/').next().unwrap_or("");
        if base.starts_with(comm) {
            return base.to_string();
        }
    }

    comm.to_string()
}

#[cfg(all(target_os = "macos", target_pointer_width = "64"))]
fn list_macos_procs() -> Option<Vec<(i32, i32, i8, String)>> {
    // Frozen macOS LP64 struct kinfo_proc ABI offsets (verified against <sys/sysctl.h>).
    const KINFO_SIZE: usize = 648;
    const OFF_P_STAT: usize = 36;
    const OFF_P_PID: usize = 40;
    const OFF_P_COMM: usize = 243;
    const COMM_LEN: usize = 17;
    const OFF_E_PPID: usize = 560;

    let mut mib: [libc::c_int; 3] = [libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_ALL];
    let mut sz: libc::size_t = 0;
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut sz,
            std::ptr::null_mut(),
            0,
        )
    } != 0
        || sz == 0
    {
        return None;
    }

    // Add headroom in case processes spawn between the two sysctl calls.
    let mut alloc = sz + KINFO_SIZE * 64;
    let mut buf = vec![0u8; alloc];
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buf.as_mut_ptr() as *mut libc::c_void,
            &mut alloc,
            std::ptr::null_mut(),
            0,
        )
    } != 0
        || !alloc.is_multiple_of(KINFO_SIZE)
    {
        return None;
    }

    let count = alloc / KINFO_SIZE;
    let mut procs = Vec::with_capacity(count);
    for idx in 0..count {
        let base = idx * KINFO_SIZE;
        let entry = &buf[base..base + KINFO_SIZE];
        let p_stat = entry[OFF_P_STAT] as i8;
        let pid = i32::from_ne_bytes(entry[OFF_P_PID..OFF_P_PID + 4].try_into().ok()?);
        let ppid = i32::from_ne_bytes(entry[OFF_E_PPID..OFF_E_PPID + 4].try_into().ok()?);
        let comm_raw = &entry[OFF_P_COMM..OFF_P_COMM + COMM_LEN];
        let nul = comm_raw
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(comm_raw.len());
        let comm = String::from_utf8_lossy(&comm_raw[..nul]).into_owned();
        procs.push((pid, ppid, p_stat, comm));
    }
    Some(procs)
}

#[cfg(all(target_os = "macos", target_pointer_width = "64"))]
pub fn pgrep(args: &[String], io: &mut Io) -> Option<i32> {
    let mut exact = false;
    let mut quiet = false;
    let mut long = false;
    let mut icase = false;
    let mut i = 0;

    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            break;
        }
        if !a.starts_with('-') || a == "-" {
            break;
        }
        for b in a[1..].bytes() {
            match b {
                b'x' => exact = true,
                b'q' => quiet = true,
                b'l' => long = true,
                b'i' => icase = true,
                _ => return None,
            }
        }
        i += 1;
    }

    let patterns = &args[i..];
    if patterns.len() != 1 || patterns[0].is_empty() {
        return None;
    }
    let pat = &patterns[0];

    // rush does not call setlocale(); fall back for non-ASCII patterns outside C locale.
    if text::locale("LC_CTYPE") != Locale::C && !pat.is_ascii() {
        return None;
    }

    let expr = if exact {
        format!("^({pat})$")
    } else {
        pat.clone()
    };
    let c_expr = CString::new(expr).ok()?;

    let mut preg: libc::regex_t = unsafe { std::mem::zeroed() };
    let mut cflags = libc::REG_EXTENDED | libc::REG_NOSUB;
    if icase {
        cflags |= libc::REG_ICASE;
    }
    if unsafe { libc::regcomp(&mut preg, c_expr.as_ptr(), cflags) } != 0 {
        return None;
    }

    let Some(procs) = list_macos_procs() else {
        unsafe { libc::regfree(&mut preg) };
        return None;
    };

    // Exclude current process and all of its ancestors (matches macOS pgrep default).
    let ppid_map: HashMap<i32, i32> = procs.iter().map(|&(pid, ppid, _, _)| (pid, ppid)).collect();
    let mut excluded: HashSet<i32> = HashSet::new();
    let mut cur = unsafe { libc::getpid() };
    while cur > 1 && excluded.insert(cur) {
        match ppid_map.get(&cur) {
            Some(&p) if p > 0 && p != cur => cur = p,
            _ => break,
        }
    }

    const SZOMB: i8 = 5;
    let mut matched = false;

    for (pid, _ppid, p_stat, comm) in procs {
        if pid <= 0 || p_stat == SZOMB || excluded.contains(&pid) {
            continue;
        }
        let name = macos_proc_name_full(pid, &comm);
        let Ok(c_name) = CString::new(name.as_str()) else {
            continue;
        };
        let rc = unsafe { libc::regexec(&preg, c_name.as_ptr(), 0, std::ptr::null_mut(), 0) };
        if rc == 0 {
            matched = true;
            if !quiet {
                if long {
                    io.str(&format!("{pid} {name}\n"));
                } else {
                    io.str(&format!("{pid}\n"));
                }
            }
        }
    }

    unsafe {
        libc::regfree(&mut preg);
    }
    Some(if matched { 0 } else { 1 })
}

#[cfg(not(all(target_os = "macos", target_pointer_width = "64")))]
pub fn pgrep(_args: &[String], _io: &mut Io) -> Option<i32> {
    None
}

// ============================================================================
// rm (non-recursive files / symlinks only; optional -f)
// ============================================================================

pub fn rm(args: &[String], io: &mut Io) -> Option<i32> {
    let mut force = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            break;
        }
        if !a.starts_with('-') || a == "-" {
            break;
        }
        for b in a[1..].bytes() {
            match b {
                b'f' => force = true,
                _ => return None,
            }
        }
        i += 1;
    }

    let files = &args[i..];
    if files.is_empty() {
        return if force { Some(0) } else { None };
    }

    // Pre-flight check on every operand before mutating anything:
    // fall back on directories, special path names, or interactive read-only prompts.
    let tty_stdin = !force && sys::isatty(0);
    for f in files {
        if f.is_empty()
            || f == "/"
            || f == "."
            || f == ".."
            || f.ends_with("/.")
            || f.ends_with("/..")
        {
            return None;
        }
        if let Ok(st) = lstat_path(f) {
            if is_dir(&st) {
                return None;
            }
            if tty_stdin {
                let is_symlink = (st.st_mode & libc::S_IFMT) == libc::S_IFLNK;
                if !is_symlink {
                    let c = sys::plain(f);
                    if unsafe { libc::access(c.as_ptr(), libc::W_OK) } != 0 {
                        return None;
                    }
                }
            }
        }
    }

    let mut exit_code = 0;
    for f in files {
        let c = sys::plain(f);
        if unsafe { libc::unlink(c.as_ptr()) } != 0 {
            let e = sys::errno();
            if force && e == libc::ENOENT {
                continue;
            }
            msg(io, &format!("rm: {f}: {}", sys::strerror(e)));
            exit_code = 1;
        }
    }
    Some(exit_code)
}

// ============================================================================
// mv (explicit non-overwriting `mv <src> <dst>` only)
// ============================================================================

pub fn mv(args: &[String], io: &mut Io) -> Option<i32> {
    let mut i = 0;
    if let Some(a) = args.first() {
        if a == "--" {
            i = 1;
        } else if a.starts_with('-') && a != "-" {
            return None;
        }
    }

    let operands = &args[i..];
    if operands.len() != 2 {
        return None;
    }
    let src = &operands[0];
    let dst = &operands[1];
    if src.is_empty() || dst.is_empty() || dst.ends_with('/') {
        return None;
    }

    // Never overwrite: if dst already exists (file, dir, or symlink), fall back to /bin/mv.
    if lstat_path(dst).is_ok() {
        return None;
    }

    let c_src = sys::plain(src);
    let c_dst = sys::plain(dst);

    #[cfg(target_os = "macos")]
    let rc = {
        const RENAME_EXCL: libc::c_uint = 0x0000_0004;
        extern "C" {
            fn renamex_np(
                from: *const libc::c_char,
                to: *const libc::c_char,
                flags: libc::c_uint,
            ) -> libc::c_int;
        }
        unsafe { renamex_np(c_src.as_ptr(), c_dst.as_ptr(), RENAME_EXCL) }
    };

    #[cfg(not(target_os = "macos"))]
    let rc = unsafe { libc::rename(c_src.as_ptr(), c_dst.as_ptr()) };

    if rc == 0 {
        return Some(0);
    }

    let e = sys::errno();
    if matches!(e, libc::EEXIST | libc::EXDEV | libc::ENOTSUP) {
        // Race created dst, or cross-filesystem move: fall back cleanly without mutation.
        return None;
    }

    msg(
        io,
        &format!("mv: rename {src} to {dst}: {}", sys::strerror(e)),
    );
    Some(1)
}

// ============================================================================
// chmod (non-recursive explicit octal mode only)
// ============================================================================

pub fn parse_octal_mode(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return None;
    }
    let v = u32::from_str_radix(s, 8).ok()?;
    if v <= 0o7777 {
        Some(v)
    } else {
        None
    }
}

pub fn chmod(args: &[String], io: &mut Io) -> Option<i32> {
    let mut i = 0;
    let mut saw_dashdash = false;
    if let Some(a) = args.first() {
        if a == "--" {
            i = 1;
            saw_dashdash = true;
        } else if a.starts_with('-') {
            return None;
        }
    }

    let rest = &args[i..];
    if rest.len() < 2 {
        return None;
    }

    let mode = parse_octal_mode(&rest[0])?;
    let files = &rest[1..];
    if !saw_dashdash && files.iter().any(|f| f.starts_with('-')) {
        return None;
    }

    let mut exit_code = 0;
    for f in files {
        let c = sys::plain(f);
        if unsafe { libc::chmod(c.as_ptr(), mode as libc::mode_t) } != 0 {
            msg(io, &format!("chmod: {f}: {}", sys::strerror(sys::errno())));
            exit_code = 1;
        }
    }
    Some(exit_code)
}

// ============================================================================
// Safe Trash redirect for agent-guarded `rm` / `rmdir` / `unlink` outside Git
// ============================================================================

fn split_name_ext(name: &str) -> (&str, Option<&str>) {
    if let Some(dot) = name.rfind('.') {
        if dot > 0 && dot + 1 < name.len() {
            return (&name[..dot], Some(&name[dot + 1..]));
        }
    }
    (name, None)
}

/// Renames, but fails if `dst` is there.
pub(crate) fn atomic_move_no_overwrite(src: &str, dst: &std::path::Path) -> Result<(), i32> {
    let dst_str = raw::os_string(dst);
    let c_src = sys::cstr(src);
    let c_dst = sys::cstr(&dst_str);

    #[cfg(target_os = "macos")]
    let rc = {
        const RENAME_EXCL: libc::c_uint = 0x0000_0004;
        extern "C" {
            fn renamex_np(
                from: *const libc::c_char,
                to: *const libc::c_char,
                flags: libc::c_uint,
            ) -> libc::c_int;
        }
        unsafe { renamex_np(c_src.as_ptr(), c_dst.as_ptr(), RENAME_EXCL) }
    };

    #[cfg(not(target_os = "macos"))]
    let rc = {
        if lstat_c(&c_dst).is_ok() {
            return Err(libc::EEXIST);
        }
        unsafe { libc::rename(c_src.as_ptr(), c_dst.as_ptr()) }
    };

    if rc == 0 {
        Ok(())
    } else {
        Err(sys::errno())
    }
}

fn move_path_to_trash(
    src: &str,
    trash_dir: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    let trimmed = src.trim_end_matches('/');
    let base_name = std::path::Path::new(trimmed)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && *n != "." && *n != "..")
        .unwrap_or("item");

    let (stem, ext) = split_name_ext(base_name);
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    for attempt in 0u32..10_000 {
        let candidate = if attempt == 0 {
            trash_dir.join(raw::os(base_name))
        } else if let Some(ext) = ext {
            trash_dir.join(raw::os(&format!("{stem}-{secs}-{attempt}.{ext}")))
        } else {
            trash_dir.join(raw::os(&format!("{base_name}-{secs}-{attempt}")))
        };

        match atomic_move_no_overwrite(trimmed, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(libc::EEXIST) => continue,
            Err(libc::EXDEV) => {
                // Cross-filesystem move: fall back to `/bin/mv -n` to a unique name in Trash.
                if candidate.exists() {
                    continue;
                }
                let status = std::process::Command::new("/bin/mv")
                    .arg("-n")
                    .arg("--")
                    .arg(raw::os(trimmed))
                    .arg(&candidate)
                    .status()
                    .map_err(|e| format!("failed to run /bin/mv: {e}"))?;
                if status.success() {
                    return Ok(candidate);
                }
                return Err(format!(
                    "/bin/mv exited with status {}",
                    status.code().unwrap_or(1)
                ));
            }
            Err(e) => return Err(sys::strerror(e)),
        }
    }

    Err(format!(
        "could not allocate unique Trash name for `{base_name}'"
    ))
}

fn is_dir_empty(path: &str) -> Result<bool, std::io::Error> {
    let mut entries = std::fs::read_dir(raw::os(path))?;
    Ok(entries.next().is_none())
}

/// Move targets of `rm`, `rmdir`, or `unlink` into Trash (`~/.Trash` or `RUSH_TRASH_DIR`)
/// instead of permanently unlinking them.
pub fn trash_rm(argv: &[String], io: &mut Io) -> i32 {
    let Some(first) = argv.first() else {
        return 0;
    };
    let first = first.replace('\0', "");
    let prog = crate::guard::base(&first);
    let args = &argv[1..];

    let mut force = false;
    let mut recursive = false;
    let mut dir_flag = false;
    let mut i = 0;

    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            i += 1;
            break;
        }
        if !a.starts_with('-') || a == "-" {
            break;
        }
        match prog {
            "rm" => match a {
                "--force" => force = true,
                "--recursive" => recursive = true,
                "--dir" => dir_flag = true,
                "--verbose" | "--interactive" | "--one-file-system" => {}
                s if s.starts_with("--") => {
                    msg_text(io, &format!("rm: illegal option {s}"));
                    return 1;
                }
                _ => {
                    for b in a[1..].bytes() {
                        match b {
                            b'f' => force = true,
                            b'r' | b'R' => recursive = true,
                            b'd' => dir_flag = true,
                            b'v' | b'i' | b'I' | b'P' | b'W' | b'x' => {}
                            _ => {
                                msg_text(io, &format!("rm: illegal option -- {}", b as char));
                                return 1;
                            }
                        }
                    }
                }
            },
            "rmdir" => match a {
                "-p" | "--parents" => {}
                _ => {
                    msg_text(io, &format!("rmdir: illegal option {a}"));
                    return 1;
                }
            },
            _ => {
                msg_text(io, &format!("{prog}: illegal option {a}"));
                return 1;
            }
        }
        i += 1;
    }

    let targets = &args[i..];
    if targets.is_empty() {
        if prog == "rm" && force {
            return 0;
        }
        msg_text(io, &format!("{prog}: missing operand"));
        return 1;
    }
    if prog == "unlink" && targets.len() != 1 {
        msg_text(io, "unlink: expected a single operand");
        return 1;
    }

    let Some(trash_dir) = crate::guard::trash_dir() else {
        msg_text(
            io,
            "rush: trash: cannot locate Trash directory ($HOME is not set)",
        );
        return 1;
    };
    if let Err(e) = std::fs::create_dir_all(&trash_dir) {
        msg_text(
            io,
            &format!(
                "rush: trash: cannot create Trash directory `{}`: {e}",
                raw::os_string(&trash_dir)
            ),
        );
        return 1;
    }

    let mut exit_code = 0;
    for target in targets {
        let st = match lstat_c(&sys::cstr(target)) {
            Ok(st) => st,
            Err(libc::ENOENT) if prog == "rm" && force => continue,
            Err(e) => {
                msg_text(io, &format!("{prog}: {target}: {}", sys::strerror(e)));
                exit_code = 1;
                continue;
            }
        };

        let target_is_dir = is_dir(&st);
        match prog {
            "rm" => {
                if target_is_dir && !recursive {
                    if dir_flag {
                        match is_dir_empty(target) {
                            Ok(true) => {}
                            Ok(false) => {
                                msg_text(io, &format!("rm: {target}: Directory not empty"));
                                exit_code = 1;
                                continue;
                            }
                            Err(e) => {
                                msg_text(io, &format!("rm: {target}: {e}"));
                                exit_code = 1;
                                continue;
                            }
                        }
                    } else {
                        msg_text(io, &format!("rm: {target}: is a directory"));
                        exit_code = 1;
                        continue;
                    }
                }
            }
            "rmdir" => {
                if !target_is_dir {
                    msg_text(io, &format!("rmdir: {target}: Not a directory"));
                    exit_code = 1;
                    continue;
                }
                match is_dir_empty(target) {
                    Ok(true) => {}
                    Ok(false) => {
                        msg_text(io, &format!("rmdir: {target}: Directory not empty"));
                        exit_code = 1;
                        continue;
                    }
                    Err(e) => {
                        msg_text(io, &format!("rmdir: {target}: {e}"));
                        exit_code = 1;
                        continue;
                    }
                }
            }
            "unlink" if target_is_dir => {
                msg_text(io, &format!("unlink: {target}: is a directory"));
                exit_code = 1;
                continue;
            }
            _ => {}
        }

        match move_path_to_trash(target, &trash_dir) {
            Ok(dst) => {
                msg_text(
                    io,
                    &format!(
                        "rush: trash: moved `{target}' -> `{}'",
                        raw::os_string(&dst)
                    ),
                );
            }
            Err(e) => {
                msg_text(io, &format!("rush: trash: `{target}': {e}"));
                exit_code = 1;
            }
        }
    }

    exit_code
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TMP_SEQ: AtomicUsize = AtomicUsize::new(1);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rush-unit-fstools-{}-{tag}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sv(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn fs_tools_edge_flags_and_errors() {
        let dir = temp_dir("main");
        let f1 = dir.join("a.txt");
        let f2 = dir.join("b.txt");
        let ro = dir.join("ro.txt");
        std::fs::write(&f1, "a\nb\nc\nd\n").unwrap();
        std::fs::write(&f2, "a\nx\nc\ny\n").unwrap();
        std::fs::write(&ro, "readonly").unwrap();
        let mut perms = std::fs::metadata(&ro).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut perms, 0o444);
        std::fs::set_permissions(&ro, perms).unwrap();

        let f1_s = f1.to_string_lossy().into_owned();
        let f2_s = f2.to_string_lossy().into_owned();
        let ro_s = ro.to_string_lossy().into_owned();

        let mut io = Io::capture();
        assert!(fstat_fd(-1).is_none());

        assert_eq!(diff(&sv(&["-u", "--", &f1_s, &f2_s]), &mut io), Some(1));
        assert!(diff(&sv(&["-Z", &f1_s, &f2_s]), &mut io).is_none());
        assert!(diff(&sv(&["--unknown", &f1_s, &f2_s]), &mut io).is_none());
        assert!(diff(&sv(&[&f1_s]), &mut io).is_none());
        assert!(diff(&sv(&[&dir.to_string_lossy(), &f2_s]), &mut io).is_none());

        let _ = du(&sv(&["-s", "--", &dir.to_string_lossy()]), &mut io);
        assert!(df(&sv(&["-Z"]), &mut io).is_none());
        assert!(df(&sv(&["--", &f1_s, &f2_s]), &mut io).is_none());
        assert!(pgrep(&sv(&["--", "nonexistent_proc_xyz_999"]), &mut io).is_some());
        assert!(pgrep(&sv(&["-Z", "x"]), &mut io).is_none());
        assert!(pgrep(&sv(&["[unclosed"]), &mut io).is_none());

        let ro_res = rm(&sv(&["--", &ro_s]), &mut io);
        if sys::isatty(0) {
            assert!(ro_res.is_none());
        } else {
            assert_eq!(ro_res, Some(0));
            std::fs::write(&ro, "readonly").unwrap();
        }
        assert_eq!(rm(&sv(&["-f", "--", &ro_s]), &mut io), Some(0));
        assert!(rm(&sv(&[]), &mut io).is_none());

        assert!(mv(&sv(&["--", &f1_s]), &mut io).is_none());
        assert!(parse_octal_mode("999").is_none());
        assert!(parse_octal_mode("").is_none());
        assert!(chmod(&sv(&["--", "644"]), &mut io).is_none());
        assert!(chmod(&sv(&["644", "-bad"]), &mut io).is_none());
        assert_eq!(chmod(&sv(&["--", "644", &f2_s]), &mut io), Some(0));
        // Wave Q: `chmod` unsupported flag & missing file error
        assert!(chmod(&sv(&["-R", "644", &f2_s]), &mut io).is_none());
        assert_eq!(
            chmod(&sv(&["644", "/no/such/chmod_target_xyz"]), &mut io),
            Some(1)
        );

        // Close split gaps in `fs_tools.rs`: normal diff (add/change/del), unified diff `-U 1`,
        // `du` recursive dir + `-h` + `-a`, `df -h` / `-k` / `-i` on a specific path, `mv`, `rm -rf`.
        let f3 = dir.join("f3.txt");
        let f4 = dir.join("f4.txt");
        std::fs::write(&f3, "one\ntwo\nthree\n").unwrap();
        std::fs::write(&f4, "one\nTWO\nthree\nfour\n").unwrap();
        let f3_s = f3.to_string_lossy().into_owned();
        let f4_s = f4.to_string_lossy().into_owned();
        assert_eq!(diff(&sv(&[&f3_s, &f4_s]), &mut io), Some(1));
        assert_eq!(diff(&sv(&["-U", "1", &f3_s, &f4_s]), &mut io), Some(1));
        assert_eq!(diff(&sv(&["-u", &f3_s, &f3_s]), &mut io), Some(0));
        assert!(diff(&sv(&["-q", &f3_s, &f4_s]), &mut io).is_none());
        let sub = dir.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("k.txt"), "hello world").unwrap();
        let _ = du(&sv(&["-a", "-h", &dir.to_string_lossy()]), &mut io);
        let _ = du(&sv(&["-k", &dir.to_string_lossy()]), &mut io);
        let _ = df(&sv(&["-h", &dir.to_string_lossy()]), &mut io);
        let _ = df(&sv(&["-i", &dir.to_string_lossy()]), &mut io);
        let moved = dir.join("moved.txt");
        assert_eq!(
            mv(&sv(&[&f4_s, &moved.to_string_lossy()]), &mut io),
            Some(0)
        );
        let _ = rm(&sv(&["-rf", &sub.to_string_lossy()]), &mut io);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
