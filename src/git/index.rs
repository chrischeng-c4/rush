//! Pure-Rust Git index (`.git/index`) v2, v3, and v4 parser.

use std::fs::{File, Metadata};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use crate::git::objects::Oid;
use crate::tools::Sha1;

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct IndexEntry {
    pub ctime_sec: u32,
    pub ctime_nsec: u32,
    pub mtime_sec: u32,
    pub mtime_nsec: u32,
    pub dev: u32,
    pub ino: u32,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub file_size: u32,
    pub oid: Oid,
    pub stage: u8,
    pub assume_valid: bool,
    pub skip_worktree: bool,
    pub intent_to_add: bool,
    pub path: Vec<u8>,
}

#[derive(Debug, Default)]
#[allow(dead_code)]
pub struct GitIndex {
    pub version: u32,
    pub entries: Vec<IndexEntry>,
    pub has_conflicts: bool,
    pub has_sparse_or_split: bool,
    pub has_intent_to_add: bool,
    pub has_assume_valid: bool,
    pub has_untracked_cache: bool,
    /// Modification time (seconds, nanoseconds) of the index file, if it was read from
    /// a file.
    pub mtime: Option<(u32, u32)>,
}

/// The object id of a blob with no content.
const EMPTY_BLOB: Oid = Oid([
    0xe6, 0x9d, 0xe2, 0x9b, 0xb2, 0xd1, 0xd6, 0x43, 0x4b, 0x8b, 0x29, 0xae, 0x77, 0x5a, 0xd8, 0xc2,
    0xe4, 0x8c, 0x53, 0x91,
]);

/// The stat values of a file that the index records.
#[derive(Clone, Copy, Debug)]
pub struct FileStat {
    pub size: u32,
    pub mtime_sec: u32,
    pub mtime_nsec: u32,
    pub ctime_sec: u32,
    pub ctime_nsec: u32,
    pub ino: u32,
    pub uid: u32,
    pub gid: u32,
}

impl From<&Metadata> for FileStat {
    fn from(m: &Metadata) -> Self {
        FileStat {
            size: m.len() as u32,
            mtime_sec: m.mtime() as u32,
            mtime_nsec: m.mtime_nsec() as u32,
            ctime_sec: m.ctime() as u32,
            ctime_nsec: m.ctime_nsec() as u32,
            ino: m.ino() as u32,
            uid: m.uid(),
            gid: m.gid(),
        }
    }
}

impl IndexEntry {
    /// Whether these are the stat values that the entry records. The device does not count: it
    /// can be another number after a restart.
    pub fn has_stat(&self, st: &FileStat) -> bool {
        self.file_size == st.size
            && self.mtime_sec == st.mtime_sec
            && self.mtime_nsec == st.mtime_nsec
            && self.ctime_sec == st.ctime_sec
            && self.ctime_nsec == st.ctime_nsec
            && self.ino == st.ino
            && self.uid == st.uid
            && self.gid == st.gid
    }

    /// The same in whole seconds, which is how git compares.
    pub fn has_stat_in_seconds(&self, st: &FileStat) -> bool {
        self.file_size == st.size
            && self.mtime_sec == st.mtime_sec
            && self.ctime_sec == st.ctime_sec
            && self.ino == st.ino
            && self.uid == st.uid
            && self.gid == st.gid
    }

    /// Puts stat values in the bytes of an entry, which are the same in every version.
    pub fn put_stat(bytes: &mut [u8], st: &FileStat, dev: u32) {
        let times = [st.ctime_sec, st.ctime_nsec, st.mtime_sec, st.mtime_nsec];
        put_u32s(bytes, 0, &times);
        put_u32s(bytes, 16, &[dev, st.ino]);
        // the mode is between them
        put_u32s(bytes, 28, &[st.uid, st.gid]);
        Self::put_size(bytes, st.size);
    }

    pub fn put_size(bytes: &mut [u8], size: u32) {
        put_u32s(bytes, 36, &[size]);
    }
}

fn put_u32s(bytes: &mut [u8], at: usize, values: &[u32]) {
    for (i, value) in values.iter().enumerate() {
        bytes[at + 4 * i..at + 4 * i + 4].copy_from_slice(&value.to_be_bytes());
    }
}

/// An index with the bytes of its file, to write it back with other stat values.
pub struct IndexFile {
    pub index: GitIndex,
    pub data: Vec<u8>,
    /// Where each entry starts in `data`.
    pub starts: Vec<usize>,
    /// `None` if there is no file.
    meta: Option<Metadata>,
}

impl IndexFile {
    pub fn load(git_dir: &Path) -> Result<Self, String> {
        let mut file = match File::open(git_dir.join("index")) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(IndexFile {
                    index: GitIndex::default(),
                    data: Vec::new(),
                    starts: Vec::new(),
                    meta: None,
                });
            }
            Err(e) => return Err(format!("read index: {e}")),
        };
        let mut starts = Vec::new();
        let (index, data, meta) = GitIndex::read_all(&mut file, Some(&mut starts))?;
        Ok(IndexFile {
            index,
            data,
            starts,
            meta: Some(meta),
        })
    }

    #[cfg(test)]
    pub fn for_test(index: GitIndex) -> Self {
        IndexFile {
            index,
            data: Vec::new(),
            starts: Vec::new(),
            meta: None,
        }
    }

    /// Whether the index is a file, not a link to one.
    pub fn is_plain_file(&self, git_dir: &Path) -> bool {
        std::fs::symlink_metadata(git_dir.join("index")).is_ok_and(|m| m.is_file())
    }

    /// Whether the index is still the file that was read.
    pub fn is_current(&self, git_dir: &Path) -> bool {
        let id = |m: &Metadata| {
            let times = (m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec());
            (m.dev(), m.ino(), m.len(), times)
        };
        let now = std::fs::symlink_metadata(git_dir.join("index"));
        matches!((&self.meta, now), (Some(old), Ok(now)) if id(old) == id(&now))
    }
}

impl GitIndex {
    /// "Racy git": a file that is not older than the index may have changed after git
    /// recorded it without any stat value changing. The modification time counts in
    /// whole seconds, as in git: a finer comparison would trust entries that git reads.
    /// The change time, with nanoseconds, is an extra check. An index with no known
    /// time is always racy.
    pub fn is_racy(&self, e: &IndexEntry) -> bool {
        self.mtime
            .is_none_or(|index| e.mtime_sec >= index.0 || (e.ctime_sec, e.ctime_nsec) >= index)
    }

    /// Whether git takes the entry as racy: by the modification time only.
    pub fn is_racy_for_git(&self, e: &IndexEntry) -> bool {
        self.mtime.is_none_or(|index| e.mtime_sec >= index.0)
    }

    /// Whether the stat values alone show that the file still has the content of the
    /// entry. `false` does not mean that it changed: the caller compares the content.
    pub fn stat_proves_clean(&self, e: &IndexEntry, st: &FileStat) -> bool {
        e.has_stat(st)
            // No time, or a file system that records whole seconds only.
            && e.mtime_sec != 0
            && (e.mtime_nsec != 0 || e.ctime_nsec != 0)
            // Git writes the size 0 to mark an entry whose content it must compare.
            && (e.file_size != 0 || e.oid == EMPTY_BLOB)
            && !self.is_racy(e)
    }

    pub fn load(git_dir: &Path) -> Result<Self, String> {
        let path = git_dir.join("index");
        let mut file = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(GitIndex::default());
            }
            Err(e) => return Err(format!("read index: {e}")),
        };
        Self::read_from(&mut file)
    }

    /// Parse an open index file. Its time and content come from the same file.
    pub fn read_from(file: &mut File) -> Result<Self, String> {
        Self::read_all(file, None).map(|(index, _, _)| index)
    }

    fn read_all(
        file: &mut File,
        starts: Option<&mut Vec<usize>>,
    ) -> Result<(Self, Vec<u8>, Metadata), String> {
        let meta = file.metadata().map_err(|e| format!("read index: {e}"))?;
        let mut data = Vec::with_capacity(meta.len() as usize);
        file.read_to_end(&mut data)
            .map_err(|e| format!("read index: {e}"))?;
        let mut index = Self::parse_with(&data, starts)?;
        index.mtime = Some((meta.mtime() as u32, meta.mtime_nsec() as u32));
        Ok((index, data, meta))
    }

    #[cfg(test)]
    pub fn parse(data: &[u8]) -> Result<Self, String> {
        Self::parse_with(data, None)
    }

    /// `starts` gets the position of each entry.
    fn parse_with(data: &[u8], mut starts: Option<&mut Vec<usize>>) -> Result<Self, String> {
        if data.len() < 12 + 20 {
            return Err("index file too short".into());
        }
        if &data[0..4] != b"DIRC" {
            return Err("invalid index signature".into());
        }
        let version = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
        if !matches!(version, 2..=4) {
            return Err(format!("unsupported index version {version}"));
        }
        let num_entries = u32::from_be_bytes([data[8], data[9], data[10], data[11]]) as usize;

        let mut entries = Vec::with_capacity(num_entries.min(65536));
        let mut has_conflicts = false;
        let mut has_sparse_or_split = false;
        let mut has_intent_to_add = false;
        let mut has_assume_valid = false;
        let mut has_untracked_cache = false;

        let mut pos = 12usize;
        let end_limit = data.len() - 20; // trailing 20-byte SHA-1 checksum
        let mut prev_path: Vec<u8> = Vec::new();

        for _ in 0..num_entries {
            let entry_start = pos;
            if let Some(starts) = &mut starts {
                starts.push(pos);
            }
            if pos + 62 > end_limit {
                return Err("truncated index entry".into());
            }
            let ctime_sec = read_u32(data, pos);
            let ctime_nsec = read_u32(data, pos + 4);
            let mtime_sec = read_u32(data, pos + 8);
            let mtime_nsec = read_u32(data, pos + 12);
            let dev = read_u32(data, pos + 16);
            let ino = read_u32(data, pos + 20);
            let mode = read_u32(data, pos + 24);
            let uid = read_u32(data, pos + 28);
            let gid = read_u32(data, pos + 32);
            let file_size = read_u32(data, pos + 36);
            let mut oid_bytes = [0u8; 20];
            oid_bytes.copy_from_slice(&data[pos + 40..pos + 60]);
            let flags = u16::from_be_bytes([data[pos + 60], data[pos + 61]]);
            pos += 62;

            let assume_valid = (flags & 0x8000) != 0;
            let extended = (flags & 0x4000) != 0;
            let stage = ((flags >> 12) & 0x03) as u8;
            let name_len_hint = (flags & 0x0fff) as usize;

            let mut skip_worktree = false;
            let mut intent_to_add = false;
            if version >= 3 && extended {
                if pos + 2 > end_limit {
                    return Err("truncated index extended flags".into());
                }
                let ext_flags = u16::from_be_bytes([data[pos], data[pos + 1]]);
                pos += 2;
                skip_worktree = (ext_flags & 0x4000) != 0;
                intent_to_add = (ext_flags & 0x2000) != 0;
            }

            let path = if version == 4 {
                let strip_len = decode_git_varint(data, &mut pos, end_limit)?;
                if strip_len > prev_path.len() {
                    return Err("invalid v4 index strip_len".into());
                }
                let nul_rel = data[pos..end_limit]
                    .iter()
                    .position(|&b| b == 0)
                    .ok_or_else(|| "missing NUL in v4 index path".to_string())?;
                let suffix = &data[pos..pos + nul_rel];
                pos += nul_rel + 1;
                let keep = prev_path.len() - strip_len;
                let mut full = Vec::with_capacity(keep + suffix.len());
                full.extend_from_slice(&prev_path[..keep]);
                full.extend_from_slice(suffix);
                prev_path = full.clone();
                full
            } else {
                let name_bytes = if name_len_hint < 0x0fff {
                    if pos + name_len_hint > end_limit {
                        return Err("truncated index path".into());
                    }
                    let slice = &data[pos..pos + name_len_hint];
                    pos += name_len_hint;
                    slice.to_vec()
                } else {
                    let nul_rel = data[pos..end_limit]
                        .iter()
                        .position(|&b| b == 0)
                        .ok_or_else(|| "missing NUL in index path".to_string())?;
                    let slice = &data[pos..pos + nul_rel];
                    pos += nul_rel;
                    slice.to_vec()
                };
                // Pad to 8-byte alignment relative to entry_start, with at least 1 NUL byte.
                let used = pos - entry_start;
                let pad = 8 - (used % 8);
                pos += pad;
                if pos > end_limit {
                    return Err("index entry padding past EOF".into());
                }
                name_bytes
            };

            if stage != 0 {
                has_conflicts = true;
            }
            if skip_worktree {
                has_sparse_or_split = true;
            }
            if intent_to_add {
                has_intent_to_add = true;
            }
            if assume_valid {
                has_assume_valid = true;
            }

            entries.push(IndexEntry {
                ctime_sec,
                ctime_nsec,
                mtime_sec,
                mtime_nsec,
                dev,
                ino,
                mode,
                uid,
                gid,
                file_size,
                oid: Oid(oid_bytes),
                stage,
                assume_valid,
                skip_worktree,
                intent_to_add,
                path,
            });
        }

        // Scan index extensions up to the 20-byte checksum to detect split-index / sparse-index.
        while pos + 8 <= end_limit {
            let sig = &data[pos..pos + 4];
            let ext_len = read_u32(data, pos + 4) as usize;
            pos += 8;
            if sig == b"link" || sig == b"sdir" || sig == b"FSMN" {
                has_sparse_or_split = true;
            }
            if sig == b"UNTR" {
                has_untracked_cache = true;
            }
            let Some(next) = pos.checked_add(ext_len) else {
                break;
            };
            if next > end_limit {
                break;
            }
            pos = next;
        }

        Ok(GitIndex {
            version,
            entries,
            has_conflicts,
            has_sparse_or_split,
            has_intent_to_add,
            has_assume_valid,
            has_untracked_cache,
            mtime: None,
        })
    }

    /// Serialize this index in canonical Git index v2 format with trailing SHA-1 checksum.
    /// Entries are sorted by `(path, stage)` as required by Git.
    pub fn serialize_v2(&self) -> Vec<u8> {
        let mut sorted = self.entries.clone();
        sorted.sort_by(|a, b| a.path.cmp(&b.path).then_with(|| a.stage.cmp(&b.stage)));

        let mut buf = Vec::with_capacity(12 + sorted.len() * 88 + 20);
        buf.extend_from_slice(b"DIRC");
        buf.extend_from_slice(&2u32.to_be_bytes());
        buf.extend_from_slice(&(sorted.len() as u32).to_be_bytes());

        for e in &sorted {
            let entry_start = buf.len();
            buf.extend_from_slice(&e.ctime_sec.to_be_bytes());
            buf.extend_from_slice(&e.ctime_nsec.to_be_bytes());
            buf.extend_from_slice(&e.mtime_sec.to_be_bytes());
            buf.extend_from_slice(&e.mtime_nsec.to_be_bytes());
            buf.extend_from_slice(&e.dev.to_be_bytes());
            buf.extend_from_slice(&e.ino.to_be_bytes());
            buf.extend_from_slice(&e.mode.to_be_bytes());
            buf.extend_from_slice(&e.uid.to_be_bytes());
            buf.extend_from_slice(&e.gid.to_be_bytes());
            buf.extend_from_slice(&e.file_size.to_be_bytes());
            buf.extend_from_slice(&e.oid.0);
            let name_len = e.path.len().min(0x0fff) as u16;
            let flags: u16 = ((e.stage as u16 & 0x03) << 12) | name_len;
            buf.extend_from_slice(&flags.to_be_bytes());
            buf.extend_from_slice(&e.path);
            let used = buf.len() - entry_start;
            let pad = 8 - (used % 8);
            buf.resize(buf.len() + pad, 0);
        }

        let mut h = Sha1::new();
        h.update(&buf);
        let checksum = h.finish_bytes();
        buf.extend_from_slice(&checksum);
        buf
    }
}

fn read_u32(data: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
}

/// Reads the number of bytes that a path of an index of version 4 takes off the path before
/// it. The encoding is the one of the offset of an OFS_DELTA entry: gitformat-index(5),
/// "Index entry", and gitformat-pack(5), "offset encoding".
fn decode_git_varint(data: &[u8], pos: &mut usize, limit: usize) -> Result<usize, String> {
    if *pos >= limit {
        return Err("truncated git varint".into());
    }
    let mut c = data[*pos];
    *pos += 1;
    let mut val = (c & 0x7f) as usize;
    while c & 0x80 != 0 {
        if *pos >= limit {
            return Err("truncated git varint".into());
        }
        val = val
            .checked_add(1)
            .and_then(|v| v.checked_shl(7))
            .ok_or_else(|| "git varint overflow".to_string())?;
        c = data[*pos];
        *pos += 1;
        val |= (c & 0x7f) as usize;
    }
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_varint(mut n: usize) -> Vec<u8> {
        let mut out = vec![(n & 0x7f) as u8];
        n >>= 7;
        while n > 0 {
            n -= 1;
            out.push(0x80 | ((n & 0x7f) as u8));
            n >>= 7;
        }
        out.reverse();
        out
    }

    fn finish_index(mut buf: Vec<u8>) -> Vec<u8> {
        let mut h = Sha1::new();
        h.update(&buf);
        buf.extend_from_slice(&h.finish_bytes());
        buf
    }

    #[test]
    fn parse_index_v3_v4_and_error_cases() {
        // Error cases
        assert!(GitIndex::parse(b"short").is_err());
        assert!(GitIndex::parse(&[0u8; 40]).is_err());
        let mut bad_ver = b"DIRC".to_vec();
        bad_ver.extend_from_slice(&5u32.to_be_bytes());
        bad_ver.extend_from_slice(&0u32.to_be_bytes());
        bad_ver.extend_from_slice(&[0u8; 20]);
        assert!(GitIndex::parse(&bad_ver).is_err());

        // Varint multi-byte roundtrip
        for v in [0usize, 1, 127, 128, 300, 16384] {
            let enc = encode_varint(v);
            let mut pos = 0;
            assert_eq!(decode_git_varint(&enc, &mut pos, enc.len()).unwrap(), v);
        }
        let mut p = 0;
        assert!(decode_git_varint(&[], &mut p, 0).is_err());
        let mut p = 0;
        assert!(decode_git_varint(&[0x80], &mut p, 1).is_err());

        // Synthetic v3 index with extended flags (skip_worktree + intent_to_add + assume_valid + stage 2)
        let mut v3 = b"DIRC".to_vec();
        v3.extend_from_slice(&3u32.to_be_bytes());
        v3.extend_from_slice(&1u32.to_be_bytes());
        v3.extend_from_slice(&[0u8; 60]); // stat + oid
        let flags: u16 = 0x8000 | 0x4000 | (2 << 12) | 5;
        v3.extend_from_slice(&flags.to_be_bytes());
        let ext_flags: u16 = 0x4000 | 0x2000; // skip_worktree | intent_to_add
        v3.extend_from_slice(&ext_flags.to_be_bytes());
        v3.extend_from_slice(b"a.txt\0");
        while !(v3.len() - 12).is_multiple_of(8) {
            v3.push(0);
        }
        let parsed = GitIndex::parse(&finish_index(v3)).expect("v3 index parses");
        assert_eq!(parsed.version, 3);
        assert!(parsed.has_conflicts);
        assert!(parsed.has_sparse_or_split);
        assert!(parsed.has_intent_to_add);
        assert!(parsed.has_assume_valid);
        assert_eq!(parsed.entries[0].path, b"a.txt");

        // Synthetic v4 index with prefix-compressed paths
        let mut v4 = b"DIRC".to_vec();
        v4.extend_from_slice(&4u32.to_be_bytes());
        v4.extend_from_slice(&2u32.to_be_bytes());
        // Entry 1: "dir/alpha.txt" (strip 0)
        v4.extend_from_slice(&[0u8; 60]);
        v4.extend_from_slice(&13u16.to_be_bytes());
        v4.extend_from_slice(&encode_varint(0));
        v4.extend_from_slice(b"dir/alpha.txt\0");
        // Entry 2: "dir/beta.txt" (strip 9 bytes "alpha.txt" from previous path)
        v4.extend_from_slice(&[0u8; 60]);
        v4.extend_from_slice(&12u16.to_be_bytes());
        v4.extend_from_slice(&encode_varint(9));
        v4.extend_from_slice(b"beta.txt\0");
        let parsed4 = GitIndex::parse(&finish_index(v4)).expect("v4 index parses");
        assert_eq!(parsed4.version, 4);
        assert_eq!(parsed4.entries[0].path, b"dir/alpha.txt");
        assert_eq!(parsed4.entries[1].path, b"dir/beta.txt");
    }
}

#[cfg(test)]
mod stat_tests {
    use super::*;

    /// An entry and the stat values that match it, in an index written later.
    fn clean() -> (GitIndex, IndexEntry, FileStat) {
        let index = GitIndex {
            mtime: Some((200, 500)),
            ..Default::default()
        };
        let entry = IndexEntry {
            ctime_sec: 100,
            ctime_nsec: 2,
            mtime_sec: 100,
            mtime_nsec: 1,
            dev: 1,
            ino: 7,
            mode: 0o100644,
            uid: 501,
            gid: 20,
            file_size: 4,
            oid: Oid([0x11; 20]),
            stage: 0,
            assume_valid: false,
            skip_worktree: false,
            intent_to_add: false,
            path: b"a".to_vec(),
        };
        let st = FileStat {
            size: 4,
            mtime_sec: 100,
            mtime_nsec: 1,
            ctime_sec: 100,
            ctime_nsec: 2,
            ino: 7,
            uid: 501,
            gid: 20,
        };
        (index, entry, st)
    }

    #[test]
    fn each_stat_value_must_match() {
        let (index, entry, st) = clean();
        assert!(index.stat_proves_clean(&entry, &st));
        let changes: [fn(&mut FileStat); 8] = [
            |s| s.size += 1,
            |s| s.mtime_sec += 1,
            |s| s.mtime_nsec += 1,
            |s| s.ctime_sec += 1,
            |s| s.ctime_nsec += 1,
            |s| s.ino += 1,
            |s| s.uid += 1,
            |s| s.gid += 1,
        ];
        for (i, change) in changes.iter().enumerate() {
            let mut other = st;
            change(&mut other);
            assert!(!index.stat_proves_clean(&entry, &other), "value {i}");
        }
    }

    #[test]
    fn stat_values_that_prove_nothing() {
        let (index, mut entry, mut st) = clean();
        (entry.mtime_sec, st.mtime_sec) = (0, 0);
        assert!(
            !index.stat_proves_clean(&entry, &st),
            "no modification time"
        );

        // A file system with whole seconds: the content must be read.
        let (index, mut entry, mut st) = clean();
        (entry.mtime_nsec, st.mtime_nsec) = (0, 0);
        assert!(
            index.stat_proves_clean(&entry, &st),
            "the change time has them"
        );
        (entry.ctime_nsec, st.ctime_nsec) = (0, 0);
        assert!(!index.stat_proves_clean(&entry, &st), "no nanoseconds");

        let (index, mut entry, mut st) = clean();
        (entry.file_size, st.size) = (0, 0);
        assert!(
            !index.stat_proves_clean(&entry, &st),
            "size 0 marks a racy entry"
        );
        entry.oid = EMPTY_BLOB;
        assert!(index.stat_proves_clean(&entry, &st), "an empty file");
    }

    /// The modification time counts in whole seconds, as in git. The change time is an
    /// extra check of rush with nanoseconds.
    #[test]
    fn racy_compares_seconds_of_mtime_and_all_of_ctime() {
        let (mut index, mut entry, mut st) = clean();
        (entry.ctime_sec, st.ctime_sec) = (150, 150);
        for (time, racy) in [
            (Some((150, 3)), false),
            (Some((150, 2)), true), // the change time
            (Some((149, 9)), true),
            (None, true),
        ] {
            index.mtime = time;
            assert_eq!(index.is_racy(&entry), racy, "ctime, {time:?}");
            assert_eq!(index.stat_proves_clean(&entry, &st), !racy, "{time:?}");
        }
        (entry.ctime_sec, st.ctime_sec) = (50, 50);
        for (time, racy) in [
            (Some((101, 0)), false),
            (Some((100, 999_999_999)), true), // later, in the same second
            (Some((100, 0)), true),
            (Some((99, 9)), true),
        ] {
            index.mtime = time;
            assert_eq!(index.is_racy(&entry), racy, "mtime, {time:?}");
            assert_eq!(index.stat_proves_clean(&entry, &st), !racy, "{time:?}");
        }
    }
}
