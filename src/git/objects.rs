//! Pure-Rust Git object store, packfile (`.idx` v2 + `.pack` with `OFS_DELTA` / `REF_DELTA`),
//! refs / `packed-refs`, revision parser, and commit/tree/tag parsers.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

use crate::tools::Sha1;
use crate::zlib_ffi::{zlib_compress, zlib_decompress, zlib_decompress_stream};

#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub struct Oid(pub [u8; 20]);

impl Oid {
    pub const ZERO: Oid = Oid([0u8; 20]);

    pub fn from_hex(s: &str) -> Option<Self> {
        if s.len() != 40 {
            return None;
        }
        let b = s.as_bytes();
        let mut out = [0u8; 20];
        for i in 0..20 {
            let hi = hex_val(b[i * 2])?;
            let lo = hex_val(b[i * 2 + 1])?;
            out[i] = (hi << 4) | lo;
        }
        Some(Oid(out))
    }

    pub fn to_hex(self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut s = String::with_capacity(40);
        for &byte in &self.0 {
            s.push(HEX[(byte >> 4) as usize] as char);
            s.push(HEX[(byte & 0x0f) as usize] as char);
        }
        s
    }

    pub fn to_short_hex(self, len: usize) -> String {
        let mut hex = self.to_hex();
        hex.truncate(len.min(40));
        hex
    }

    pub fn matches_hex_prefix(&self, prefix_lower: &str) -> bool {
        let bytes = prefix_lower.as_bytes();
        let full_bytes = bytes.len() / 2;
        for i in 0..full_bytes {
            let Some(hi) = hex_val(bytes[i * 2]) else {
                return false;
            };
            let Some(lo) = hex_val(bytes[i * 2 + 1]) else {
                return false;
            };
            if self.0[i] != ((hi << 4) | lo) {
                return false;
            }
        }
        if bytes.len() % 2 == 1 {
            let Some(hi) = hex_val(bytes[full_bytes * 2]) else {
                return false;
            };
            if (self.0[full_bytes] >> 4) != hi {
                return false;
            }
        }
        true
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn hash_blob(data: &[u8]) -> Oid {
    let mut h = Sha1::new();
    let header = format!("blob {}\0", data.len());
    h.update(header.as_bytes());
    h.update(data);
    Oid(h.finish_bytes())
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum ObjType {
    Commit,
    Tree,
    Blob,
    Tag,
}

#[allow(dead_code)]
impl ObjType {
    pub fn as_str(&self) -> &'static str {
        match self {
            ObjType::Commit => "commit",
            ObjType::Tree => "tree",
            ObjType::Blob => "blob",
            ObjType::Tag => "tag",
        }
    }
}

#[derive(Clone, Debug)]
pub struct GitObject {
    pub kind: ObjType,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug)]
pub struct Signature {
    pub name: String,
    pub email: String,
    pub timestamp: i64,
    pub tz: String,
}

#[derive(Clone, Debug)]
pub struct Commit {
    pub tree: Oid,
    pub parents: Vec<Oid>,
    pub author: Signature,
    pub committer: Signature,
    pub encoding: Option<String>,
    pub message: String,
}

#[derive(Clone, Debug)]
pub struct TreeEntry {
    pub mode: u32,
    pub name: Vec<u8>,
    pub oid: Oid,
}

impl TreeEntry {
    pub fn obj_type(&self) -> &'static str {
        match self.mode {
            0o040000 => "tree",
            0o160000 => "commit",
            _ => "blob",
        }
    }

    pub fn is_tree(&self) -> bool {
        self.mode == 0o040000
    }
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct Tag {
    pub object: Oid,
    pub object_type: ObjType,
}

#[derive(Clone, Debug)]
pub enum HeadRef {
    Symbolic(String),
    Detached(Oid),
}

#[derive(Clone, Debug)]
pub enum RefTarget {
    Direct(Oid),
    Symbolic(String),
}

struct PackFile {
    idx_data: Vec<u8>,
    num_objects: u32,
    pack_file: File,
    pack_len: u64,
}

impl PackFile {
    fn open(idx_path: &Path) -> Result<Self, String> {
        let idx_data = std::fs::read(idx_path).map_err(|e| format!("read idx: {e}"))?;
        if idx_data.len() < 8 + 256 * 4 + 40 {
            return Err("idx too small".into());
        }
        if &idx_data[0..4] != b"\xfftOc" {
            return Err("unsupported idx v1".into());
        }
        let ver = u32::from_be_bytes([idx_data[4], idx_data[5], idx_data[6], idx_data[7]]);
        if ver != 2 {
            return Err(format!("unsupported idx version {ver}"));
        }
        let fanout_end = 8 + 255 * 4;
        let num_objects = u32::from_be_bytes([
            idx_data[fanout_end],
            idx_data[fanout_end + 1],
            idx_data[fanout_end + 2],
            idx_data[fanout_end + 3],
        ]);
        let n = num_objects as usize;
        let min_len = 8 + 256 * 4 + n * 20 + n * 4 + n * 4 + 40;
        if idx_data.len() < min_len {
            return Err("truncated idx v2".into());
        }
        let pack_path = idx_path.with_extension("pack");
        let pack_file = File::open(&pack_path).map_err(|e| format!("open pack: {e}"))?;
        let pack_len = pack_file
            .metadata()
            .map_err(|e| format!("stat pack: {e}"))?
            .len();
        Ok(PackFile {
            idx_data,
            num_objects,
            pack_file,
            pack_len,
        })
    }

    fn fanout(&self, b: u8) -> u32 {
        let off = 8 + (b as usize) * 4;
        u32::from_be_bytes([
            self.idx_data[off],
            self.idx_data[off + 1],
            self.idx_data[off + 2],
            self.idx_data[off + 3],
        ])
    }

    fn oid_at(&self, idx: usize) -> [u8; 20] {
        let off = 8 + 256 * 4 + idx * 20;
        let mut out = [0u8; 20];
        out.copy_from_slice(&self.idx_data[off..off + 20]);
        out
    }

    fn offset_at(&self, idx: usize) -> Result<u64, String> {
        let n = self.num_objects as usize;
        let off_table = 8 + 256 * 4 + n * 20 + n * 4;
        let p = off_table + idx * 4;
        let v = u32::from_be_bytes([
            self.idx_data[p],
            self.idx_data[p + 1],
            self.idx_data[p + 2],
            self.idx_data[p + 3],
        ]);
        if v & 0x8000_0000 == 0 {
            Ok(v as u64)
        } else {
            let large_idx = (v & 0x7fff_ffff) as usize;
            let large_table = off_table + n * 4;
            let lp = large_table + large_idx * 8;
            if lp + 8 > self.idx_data.len() {
                return Err("idx large offset out of range".into());
            }
            Ok(u64::from_be_bytes([
                self.idx_data[lp],
                self.idx_data[lp + 1],
                self.idx_data[lp + 2],
                self.idx_data[lp + 3],
                self.idx_data[lp + 4],
                self.idx_data[lp + 5],
                self.idx_data[lp + 6],
                self.idx_data[lp + 7],
            ]))
        }
    }

    fn find_offset(&self, oid: &Oid) -> Result<Option<u64>, String> {
        let first = oid.0[0];
        let mut lo = if first == 0 {
            0
        } else {
            self.fanout(first - 1) as usize
        };
        let mut hi = self.fanout(first) as usize;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let mid_oid = self.oid_at(mid);
            match mid_oid.cmp(&oid.0) {
                std::cmp::Ordering::Equal => return Ok(Some(self.offset_at(mid)?)),
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        Ok(None)
    }

    fn collect_prefix_matches(&self, prefix_lower: &str, out: &mut Vec<Oid>) {
        if prefix_lower.len() < 2 {
            return;
        }
        let Some(hi_nib) = hex_val(prefix_lower.as_bytes()[0]) else {
            return;
        };
        let Some(lo_nib) = hex_val(prefix_lower.as_bytes()[1]) else {
            return;
        };
        let first = (hi_nib << 4) | lo_nib;
        let lo = if first == 0 {
            0
        } else {
            self.fanout(first - 1) as usize
        };
        let hi = self.fanout(first) as usize;
        for idx in lo..hi {
            let candidate = Oid(self.oid_at(idx));
            if candidate.matches_hex_prefix(prefix_lower) {
                out.push(candidate);
            }
        }
    }

    fn has_other_with_prefix(&self, oid: &Oid, hex_prefix: &str) -> bool {
        let first = oid.0[0];
        let lo = if first == 0 {
            0
        } else {
            self.fanout(first - 1) as usize
        };
        let hi = self.fanout(first) as usize;
        for idx in lo..hi {
            let cand = Oid(self.oid_at(idx));
            if cand != *oid && cand.matches_hex_prefix(hex_prefix) {
                return true;
            }
        }
        false
    }

    fn read_bytes_at(&self, offset: u64, len: usize) -> Result<Vec<u8>, String> {
        if offset >= self.pack_len {
            return Err("pack offset out of range".into());
        }
        let actual = len.min((self.pack_len - offset) as usize);
        let mut buf = vec![0u8; actual];
        let mut done = 0;
        while done < actual {
            let n = self
                .pack_file
                .read_at(&mut buf[done..], offset + done as u64)
                .map_err(|e| format!("pack read_at: {e}"))?;
            if n == 0 {
                break;
            }
            done += n;
        }
        buf.truncate(done);
        Ok(buf)
    }

    fn inflate_at(&self, offset: u64, expected_size: usize) -> Result<Vec<u8>, String> {
        let mut window = expected_size
            .saturating_add(4096)
            .clamp(4096, 2 * 1024 * 1024);
        let max_avail = self.pack_len.saturating_sub(offset) as usize;
        loop {
            let to_read = window.min(max_avail);
            let chunk = self.read_bytes_at(offset, to_read)?;
            match zlib_decompress_stream(&chunk, Some(expected_size)) {
                Ok((data, _)) => return Ok(data),
                Err(_) if to_read < max_avail => {
                    window = window.saturating_mul(2).min(max_avail);
                }
                Err(e) => return Err(e),
            }
        }
    }
}

pub struct ObjectStore {
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub objects_dir: PathBuf,
    packs: RefCell<Option<Vec<PackFile>>>,
    packed_refs: RefCell<Option<HashMap<String, Oid>>>,
}

impl ObjectStore {
    pub fn new(git_dir: PathBuf, common_dir: PathBuf) -> Result<Self, String> {
        let objects_dir = common_dir.join("objects");
        if objects_dir.join("info/alternates").exists() {
            return Err("alternates not supported".into());
        }
        Ok(ObjectStore {
            git_dir,
            common_dir,
            objects_dir,
            packs: RefCell::new(None),
            packed_refs: RefCell::new(None),
        })
    }

    fn ensure_packs(&self) -> Result<(), String> {
        if self.packs.borrow().is_some() {
            return Ok(());
        }
        let mut loaded = Vec::new();
        let pack_dir = self.objects_dir.join("pack");
        if let Ok(rd) = std::fs::read_dir(&pack_dir) {
            let mut idx_paths: Vec<PathBuf> = rd
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("idx"))
                .collect();
            idx_paths.sort();
            for idx_path in idx_paths {
                loaded.push(PackFile::open(&idx_path)?);
            }
        }
        *self.packs.borrow_mut() = Some(loaded);
        Ok(())
    }

    fn ensure_packed_refs(&self) -> Result<(), String> {
        if self.packed_refs.borrow().is_some() {
            return Ok(());
        }
        let mut map = HashMap::new();
        let path = self.common_dir.join("packed-refs");
        if let Ok(bytes) = std::fs::read(&path) {
            let text = std::str::from_utf8(&bytes).map_err(|_| "invalid packed-refs utf8")?;
            for line in text.lines() {
                let line = line.trim_end_matches('\r');
                if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
                    continue;
                }
                if let Some((hex, name)) = line.split_once(' ') {
                    if let Some(oid) = Oid::from_hex(hex) {
                        map.insert(name.to_string(), oid);
                    }
                }
            }
        }
        *self.packed_refs.borrow_mut() = Some(map);
        Ok(())
    }

    pub fn object_exists(&self, oid: &Oid) -> bool {
        let hex = oid.to_hex();
        if self.objects_dir.join(&hex[0..2]).join(&hex[2..]).exists() {
            return true;
        }
        if self.ensure_packs().is_ok() {
            if let Some(packs) = self.packs.borrow().as_ref() {
                for p in packs {
                    if matches!(p.find_offset(oid), Ok(Some(_))) {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub fn read_object(&self, oid: &Oid) -> Result<GitObject, String> {
        let hex = oid.to_hex();
        let loose_path = self.objects_dir.join(&hex[0..2]).join(&hex[2..]);
        if let Ok(compressed) = std::fs::read(&loose_path) {
            let raw = zlib_decompress(&compressed)?;
            return parse_loose_object(&raw);
        }
        self.ensure_packs()?;
        let packs_ref = self.packs.borrow();
        let packs = packs_ref.as_ref().unwrap();
        for (pack_idx, pack) in packs.iter().enumerate() {
            if let Some(offset) = pack.find_offset(oid)? {
                return self.read_pack_entry(packs, pack_idx, offset, 0);
            }
        }
        Err(format!("object not found: {hex}"))
    }

    fn read_pack_entry(
        &self,
        packs: &[PackFile],
        pack_idx: usize,
        offset: u64,
        depth: usize,
    ) -> Result<GitObject, String> {
        if depth > 64 {
            return Err("pack delta chain too deep".into());
        }
        let pack = &packs[pack_idx];
        let hdr = pack.read_bytes_at(offset, 64)?;
        if hdr.is_empty() {
            return Err("empty pack entry header".into());
        }
        let mut pos = 0usize;
        let mut c = hdr[pos];
        pos += 1;
        let obj_type = (c >> 4) & 0x07;
        let mut size: usize = (c & 0x0f) as usize;
        let mut shift = 4usize;
        while c & 0x80 != 0 {
            if pos >= hdr.len() {
                return Err("truncated pack entry header".into());
            }
            c = hdr[pos];
            pos += 1;
            size |= ((c & 0x7f) as usize) << shift;
            shift += 7;
        }

        match obj_type {
            1 => {
                let data = pack.inflate_at(offset + pos as u64, size)?;
                Ok(GitObject {
                    kind: ObjType::Commit,
                    data,
                })
            }
            2 => {
                let data = pack.inflate_at(offset + pos as u64, size)?;
                Ok(GitObject {
                    kind: ObjType::Tree,
                    data,
                })
            }
            3 => {
                let data = pack.inflate_at(offset + pos as u64, size)?;
                Ok(GitObject {
                    kind: ObjType::Blob,
                    data,
                })
            }
            4 => {
                let data = pack.inflate_at(offset + pos as u64, size)?;
                Ok(GitObject {
                    kind: ObjType::Tag,
                    data,
                })
            }
            6 => {
                // OFS_DELTA
                if pos >= hdr.len() {
                    return Err("truncated OFS_DELTA".into());
                }
                let mut dc = hdr[pos];
                pos += 1;
                let mut neg_ofs: u64 = (dc & 0x7f) as u64;
                while dc & 0x80 != 0 {
                    if pos >= hdr.len() {
                        return Err("truncated OFS_DELTA offset".into());
                    }
                    dc = hdr[pos];
                    pos += 1;
                    neg_ofs = ((neg_ofs + 1) << 7) | ((dc & 0x7f) as u64);
                }
                let base_offset = offset
                    .checked_sub(neg_ofs)
                    .ok_or_else(|| "invalid OFS_DELTA base offset".to_string())?;
                let delta = pack.inflate_at(offset + pos as u64, size)?;
                let base = self.read_pack_entry(packs, pack_idx, base_offset, depth + 1)?;
                let patched = apply_delta(&base.data, &delta)?;
                Ok(GitObject {
                    kind: base.kind,
                    data: patched,
                })
            }
            7 => {
                // REF_DELTA
                if pos + 20 > hdr.len() {
                    return Err("truncated REF_DELTA".into());
                }
                let mut base_bytes = [0u8; 20];
                base_bytes.copy_from_slice(&hdr[pos..pos + 20]);
                pos += 20;
                let base_oid = Oid(base_bytes);
                let delta = pack.inflate_at(offset + pos as u64, size)?;
                let base = self.read_object_with_packs(packs, &base_oid, depth + 1)?;
                let patched = apply_delta(&base.data, &delta)?;
                Ok(GitObject {
                    kind: base.kind,
                    data: patched,
                })
            }
            _ => Err(format!("unknown pack object type {obj_type}")),
        }
    }

    fn read_object_with_packs(
        &self,
        packs: &[PackFile],
        oid: &Oid,
        depth: usize,
    ) -> Result<GitObject, String> {
        let hex = oid.to_hex();
        let loose_path = self.objects_dir.join(&hex[0..2]).join(&hex[2..]);
        if let Ok(compressed) = std::fs::read(&loose_path) {
            let raw = zlib_decompress(&compressed)?;
            return parse_loose_object(&raw);
        }
        for (pack_idx, pack) in packs.iter().enumerate() {
            if let Some(offset) = pack.find_offset(oid)? {
                return self.read_pack_entry(packs, pack_idx, offset, depth);
            }
        }
        Err(format!("base object not found: {hex}"))
    }

    /// Estimate default short hash length matching Git's `default_abbrev` algorithm.
    pub fn default_abbrev_len(&self) -> usize {
        let mut approx_objects: u64 = 0;
        if self.ensure_packs().is_ok() {
            if let Some(packs) = self.packs.borrow().as_ref() {
                for p in packs {
                    approx_objects = approx_objects.saturating_add(p.num_objects as u64);
                }
            }
        }
        // Git estimates loose object count as 256 * count(objects/17)
        if let Ok(rd) = std::fs::read_dir(self.objects_dir.join("17")) {
            let c = rd.filter_map(|e| e.ok()).count() as u64;
            approx_objects = approx_objects.saturating_add(c.saturating_mul(256));
        }
        if approx_objects == 0 {
            return 7;
        }
        let msb = 63 - approx_objects.leading_zeros() as usize;
        let len = msb.div_ceil(2) + 1;
        len.clamp(7, 40)
    }

    /// Abbreviate `oid` to at least `min_len` (or Git's default auto-abbrev), extending
    /// if necessary so it is unique across loose objects and packs.
    pub fn short_oid(&self, oid: &Oid, min_len: Option<usize>) -> String {
        let hex = oid.to_hex();
        let mut len = min_len.unwrap_or_else(|| self.default_abbrev_len()).clamp(4, 40);
        let loose_dir = self.objects_dir.join(&hex[0..2]);
        let loose_entries: Vec<String> = std::fs::read_dir(&loose_dir)
            .ok()
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter_map(|e| e.file_name().into_string().ok())
                    .collect()
            })
            .unwrap_or_default();
        let _ = self.ensure_packs();
        let packs_ref = self.packs.borrow();

        while len < 40 {
            let prefix = &hex[..len];
            let suffix_prefix = &hex[2..len];
            let mut collides = false;
            for name in &loose_entries {
                if name.len() == 38 && name != &hex[2..] && name.starts_with(suffix_prefix) {
                    collides = true;
                    break;
                }
            }
            if !collides {
                if let Some(packs) = packs_ref.as_ref() {
                    for p in packs {
                        if p.has_other_with_prefix(oid, prefix) {
                            collides = true;
                            break;
                        }
                    }
                }
            }
            if !collides {
                break;
            }
            len += 1;
        }
        hex[..len].to_string()
    }

    pub fn resolve_prefix(&self, prefix: &str) -> Result<Option<Oid>, String> {
        if prefix.len() < 4 || prefix.len() > 40 || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(None);
        }
        let low = prefix.to_ascii_lowercase();
        if low.len() == 40 {
            if let Some(oid) = Oid::from_hex(&low) {
                if self.object_exists(&oid) {
                    return Ok(Some(oid));
                }
            }
            return Ok(None);
        }
        let mut matches = Vec::new();
        let dir = self.objects_dir.join(&low[0..2]);
        if let Ok(rd) = std::fs::read_dir(&dir) {
            let tail = &low[2..];
            for entry in rd.filter_map(|e| e.ok()) {
                if let Ok(name) = entry.file_name().into_string() {
                    if name.len() == 38 && name.starts_with(tail) {
                        let full = format!("{}{}", &low[0..2], name);
                        if let Some(oid) = Oid::from_hex(&full) {
                            matches.push(oid);
                        }
                    }
                }
            }
        }
        self.ensure_packs()?;
        if let Some(packs) = self.packs.borrow().as_ref() {
            for p in packs {
                p.collect_prefix_matches(&low, &mut matches);
            }
        }
        matches.sort();
        matches.dedup();
        match matches.len() {
            0 => Ok(None),
            1 => Ok(Some(matches[0])),
            _ => Err(format!("short object ID {prefix} is ambiguous")),
        }
    }

    pub fn read_head(&self) -> Result<HeadRef, String> {
        let raw = std::fs::read_to_string(self.git_dir.join("HEAD"))
            .map_err(|e| format!("read HEAD: {e}"))?;
        let line = raw.trim();
        if let Some(target) = line.strip_prefix("ref:") {
            Ok(HeadRef::Symbolic(target.trim().to_string()))
        } else if let Some(oid) = Oid::from_hex(line) {
            Ok(HeadRef::Detached(oid))
        } else {
            Err("invalid HEAD".into())
        }
    }

    fn is_worktree_local_ref(name: &str) -> bool {
        matches!(
            name,
            "HEAD" | "FETCH_HEAD" | "ORIG_HEAD" | "MERGE_HEAD" | "CHERRY_PICK_HEAD" | "REVERT_HEAD"
        ) || name.starts_with("refs/bisect/")
            || name.starts_with("refs/worktree/")
            || name.starts_with("refs/rewritten/")
    }

    pub fn read_ref_raw(&self, name: &str) -> Result<Option<RefTarget>, String> {
        let base = if Self::is_worktree_local_ref(name) {
            &self.git_dir
        } else {
            &self.common_dir
        };
        let path = base.join(name);
        if let Ok(raw) = std::fs::read_to_string(&path) {
            let line = raw.trim();
            if let Some(sym) = line.strip_prefix("ref:") {
                return Ok(Some(RefTarget::Symbolic(sym.trim().to_string())));
            }
            if let Some(oid) = Oid::from_hex(line) {
                return Ok(Some(RefTarget::Direct(oid)));
            }
            return Err(format!("invalid ref {name}"));
        }
        if !Self::is_worktree_local_ref(name) {
            self.ensure_packed_refs()?;
            if let Some(map) = self.packed_refs.borrow().as_ref() {
                if let Some(&oid) = map.get(name) {
                    return Ok(Some(RefTarget::Direct(oid)));
                }
            }
        }
        Ok(None)
    }

    pub fn resolve_ref(&self, name: &str) -> Result<Option<Oid>, String> {
        let mut cur = name.to_string();
        for _ in 0..10 {
            match self.read_ref_raw(&cur)? {
                Some(RefTarget::Direct(oid)) => return Ok(Some(oid)),
                Some(RefTarget::Symbolic(next)) => cur = next,
                None => return Ok(None),
            }
        }
        Err("symbolic ref loop".into())
    }

    /// List all refs starting with `prefix` (e.g., `"refs/heads/"` or `"refs/remotes/"`),
    /// sorted lexicographically by ref name, with loose refs overriding `packed-refs`.
    pub fn list_refs(&self, prefix: &str) -> Result<Vec<(String, RefTarget)>, String> {
        let mut map: BTreeMap<String, RefTarget> = BTreeMap::new();
        self.ensure_packed_refs()?;
        if let Some(packed) = self.packed_refs.borrow().as_ref() {
            for (name, &oid) in packed {
                if name.starts_with(prefix) {
                    map.insert(name.clone(), RefTarget::Direct(oid));
                }
            }
        }
        let dir = self.common_dir.join(prefix.trim_end_matches('/'));
        if dir.is_dir() {
            walk_loose_refs(&dir, prefix.trim_end_matches('/'), &mut map)?;
        }
        Ok(map.into_iter().collect())
    }

    /// Resolve a Git revision expression (`HEAD`, `@`, refs, OIDs, `~N`, `^N`, `^{type}`, `<rev>:<path>`).
    pub fn resolve_rev(&self, spec: &str) -> Result<Option<Oid>, String> {
        if spec.is_empty() {
            return Ok(None);
        }
        // Check `<rev>:<path>` (only if ':' is not part of `^{...}` or reflog `@{...}`).
        if let Some(colon) = find_path_colon(spec) {
            let rev_part = &spec[..colon];
            let path_part = &spec[colon + 1..];
            if rev_part.is_empty() {
                // `:path` reads from index -> not handled by rev resolver
                return Err("index stage spec".into());
            }
            let Some(base_oid) = self.resolve_rev(rev_part)? else {
                return Ok(None);
            };
            let tree_oid = self.resolve_tree(&base_oid)?;
            if path_part.is_empty() {
                return Ok(Some(tree_oid));
            }
            return self.resolve_tree_path(&tree_oid, path_part);
        }

        // Reject reflog `@{...}` or search `:/...` -> fallback
        if spec.contains("@{") || spec.contains(":/") {
            return Err("unsupported rev syntax".into());
        }

        // Split base revision from suffix operators (`~`, `^`)
        let split_at = spec
            .find(['~', '^'])
            .unwrap_or(spec.len());
        let base_str = &spec[..split_at];
        let mut suffix = &spec[split_at..];

        let mut oid = match self.resolve_base_rev(base_str)? {
            Some(o) => o,
            None => return Ok(None),
        };

        while !suffix.is_empty() {
            if let Some(rest) = suffix.strip_prefix('~') {
                let digits_end = rest
                    .find(|c: char| !c.is_ascii_digit())
                    .unwrap_or(rest.len());
                let count: usize = if digits_end == 0 {
                    1
                } else {
                    rest[..digits_end]
                        .parse()
                        .map_err(|_| "invalid ~N".to_string())?
                };
                suffix = &rest[digits_end..];
                for _ in 0..count {
                    let c = self.resolve_commit(&oid)?;
                    match c.parents.first() {
                        Some(&p) => oid = p,
                        None => return Ok(None),
                    }
                }
            } else if let Some(rest) = suffix.strip_prefix('^') {
                if let Some(brace_rest) = rest.strip_prefix('{') {
                    let close = brace_rest
                        .find('}')
                        .ok_or_else(|| "unclosed ^{...}".to_string())?;
                    let target = &brace_rest[..close];
                    suffix = &brace_rest[close + 1..];
                    match target {
                        "" => oid = self.peel_tags(&oid)?,
                        "commit" => {
                            oid = self.peel_tags(&oid)?;
                            let obj = self.read_object(&oid)?;
                            if obj.kind != ObjType::Commit {
                                return Ok(None);
                            }
                        }
                        "tree" => {
                            oid = self.resolve_tree(&oid)?;
                        }
                        "blob" => {
                            oid = self.peel_tags(&oid)?;
                            let obj = self.read_object(&oid)?;
                            if obj.kind != ObjType::Blob {
                                return Ok(None);
                            }
                        }
                        _ => return Err(format!("unsupported peel ^{{{target}}}")),
                    }
                } else {
                    let digits_end = rest
                        .find(|c: char| !c.is_ascii_digit())
                        .unwrap_or(rest.len());
                    let n: usize = if digits_end == 0 {
                        1
                    } else {
                        rest[..digits_end]
                            .parse()
                            .map_err(|_| "invalid ^N".to_string())?
                    };
                    suffix = &rest[digits_end..];
                    if n == 0 {
                        oid = self.peel_tags(&oid)?;
                        let obj = self.read_object(&oid)?;
                        if obj.kind != ObjType::Commit {
                            return Ok(None);
                        }
                    } else {
                        let c = self.resolve_commit(&oid)?;
                        match c.parents.get(n - 1) {
                            Some(&p) => oid = p,
                            None => return Ok(None),
                        }
                    }
                }
            } else {
                return Err("invalid rev suffix".into());
            }
        }

        Ok(Some(oid))
    }

    fn resolve_base_rev(&self, base: &str) -> Result<Option<Oid>, String> {
        let name = if base == "@" { "HEAD" } else { base };
        // 1. Direct ref / HEAD
        if name == "HEAD" || name.starts_with("refs/") || Self::is_worktree_local_ref(name) {
            if let Some(oid) = self.resolve_ref(name)? {
                return Ok(Some(oid));
            }
        }
        // 2. Full 40-hex OID (check before dwim refs, or after? Git checks refs first, then OID,
        //    unless unambiguous; checking refs first matches git's dwim rule!)
        for candidate in [
            format!("refs/{name}"),
            format!("refs/tags/{name}"),
            format!("refs/heads/{name}"),
            format!("refs/remotes/{name}"),
            format!("refs/remotes/{name}/HEAD"),
        ] {
            if let Some(oid) = self.resolve_ref(&candidate)? {
                return Ok(Some(oid));
            }
        }
        // 3. Full or abbreviated OID
        if let Some(oid) = self.resolve_prefix(name)? {
            return Ok(Some(oid));
        }
        Ok(None)
    }

    pub fn peel_tags(&self, oid: &Oid) -> Result<Oid, String> {
        let mut cur = *oid;
        for _ in 0..10 {
            let obj = self.read_object(&cur)?;
            if obj.kind == ObjType::Tag {
                let tag = parse_tag(&obj.data)?;
                cur = tag.object;
            } else {
                return Ok(cur);
            }
        }
        Err("tag peel loop".into())
    }

    pub fn resolve_commit(&self, oid: &Oid) -> Result<Commit, String> {
        let peeled = self.peel_tags(oid)?;
        let obj = self.read_object(&peeled)?;
        if obj.kind != ObjType::Commit {
            return Err("not a commit".into());
        }
        parse_commit(&obj.data)
    }

    pub fn resolve_tree(&self, oid: &Oid) -> Result<Oid, String> {
        let peeled = self.peel_tags(oid)?;
        let obj = self.read_object(&peeled)?;
        match obj.kind {
            ObjType::Tree => Ok(peeled),
            ObjType::Commit => Ok(parse_commit(&obj.data)?.tree),
            _ => Err("not a tree-ish".into()),
        }
    }

    pub fn resolve_tree_path(&self, tree_oid: &Oid, path: &str) -> Result<Option<Oid>, String> {
        let trimmed = path.trim_matches('/');
        if trimmed.is_empty() {
            return Ok(Some(*tree_oid));
        }
        let mut cur_oid = *tree_oid;
        let parts: Vec<&str> = trimmed.split('/').collect();
        for (i, part) in parts.iter().enumerate() {
            let obj = self.read_object(&cur_oid)?;
            if obj.kind != ObjType::Tree {
                return Ok(None);
            }
            let entries = parse_tree(&obj.data)?;
            let Some(found) = entries.into_iter().find(|e| e.name == part.as_bytes()) else {
                return Ok(None);
            };
            cur_oid = found.oid;
            if i + 1 < parts.len() && !found.is_tree() {
                return Ok(None);
            }
        }
        Ok(Some(cur_oid))
    }

    /// Recursively flatten a tree into `path_bytes -> (mode, oid)`.
    pub fn flatten_tree(&self, tree_oid: &Oid) -> Result<BTreeMap<Vec<u8>, (u32, Oid)>, String> {
        let mut out = BTreeMap::new();
        self.flatten_tree_rec(tree_oid, &mut Vec::new(), &mut out)?;
        Ok(out)
    }

    fn flatten_tree_rec(
        &self,
        tree_oid: &Oid,
        prefix: &mut Vec<u8>,
        out: &mut BTreeMap<Vec<u8>, (u32, Oid)>,
    ) -> Result<(), String> {
        let obj = self.read_object(tree_oid)?;
        if obj.kind != ObjType::Tree {
            return Err("expected tree object".into());
        }
        let entries = parse_tree(&obj.data)?;
        let saved_len = prefix.len();
        for entry in entries {
            prefix.truncate(saved_len);
            if !prefix.is_empty() {
                prefix.push(b'/');
            }
            prefix.extend_from_slice(&entry.name);
            if entry.is_tree() {
                self.flatten_tree_rec(&entry.oid, prefix, out)?;
            } else {
                out.insert(prefix.clone(), (entry.mode, entry.oid));
            }
        }
        prefix.truncate(saved_len);
        Ok(())
    }

    /// Write a loose object (`<type> <len>\0<data>`) atomically into `objects/<xx>/<38>`
    /// using `zlib_compress`. Returns the computed SHA-1 `Oid`.
    pub fn write_loose_object(&self, kind: ObjType, data: &[u8]) -> Result<Oid, String> {
        let header = format!("{} {}\0", kind.as_str(), data.len());
        let mut raw = Vec::with_capacity(header.len() + data.len());
        raw.extend_from_slice(header.as_bytes());
        raw.extend_from_slice(data);

        let mut h = Sha1::new();
        h.update(&raw);
        let oid = Oid(h.finish_bytes());

        if self.object_exists(&oid) {
            return Ok(oid);
        }

        let hex = oid.to_hex();
        let dir = self.objects_dir.join(&hex[0..2]);
        std::fs::create_dir_all(&dir).map_err(|e| format!("mkdir objects: {e}"))?;
        let final_path = dir.join(&hex[2..]);
        if final_path.exists() {
            return Ok(oid);
        }

        let compressed = zlib_compress(&raw)?;
        let tmp_name = format!(
            "tmp_obj_{}_{}",
            std::process::id(),
            &hex[2..10]
        );
        let tmp_path = dir.join(tmp_name);
        {
            let mut f = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp_path)
                .map_err(|e| format!("create tmp obj: {e}"))?;
            f.write_all(&compressed)
                .map_err(|e| format!("write tmp obj: {e}"))?;
        }
        // Make read-only like Git loose objects (0444)
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o444));
        }
        if let Err(e) = std::fs::rename(&tmp_path, &final_path) {
            let _ = std::fs::remove_file(&tmp_path);
            if !final_path.exists() {
                return Err(format!("rename loose obj: {e}"));
            }
        }
        Ok(oid)
    }

    /// Returns `true` if `ancestor` is reachable from `descendant` (including equality).
    pub fn is_ancestor(&self, ancestor: &Oid, descendant: &Oid) -> Result<bool, String> {
        if ancestor == descendant {
            return Ok(true);
        }
        let mut visited: HashSet<Oid> = HashSet::new();
        let mut stack = vec![*descendant];
        while let Some(cur) = stack.pop() {
            if !visited.insert(cur) {
                continue;
            }
            if visited.len() > 50_000 {
                return Err("commit graph too large".into());
            }
            let c = self.resolve_commit(&cur)?;
            for p in c.parents {
                if p == *ancestor {
                    return Ok(true);
                }
                if !visited.contains(&p) {
                    stack.push(p);
                }
            }
        }
        Ok(false)
    }

    /// Copy all objects reachable from `root` that are missing in `dst` as loose objects.
    pub fn copy_reachable_objects(&self, dst: &ObjectStore, root: &Oid) -> Result<(), String> {
        let mut visited: HashSet<Oid> = HashSet::new();
        let mut stack = vec![*root];
        while let Some(oid) = stack.pop() {
            if !visited.insert(oid) || dst.object_exists(&oid) {
                continue;
            }
            let obj = self.read_object(&oid)?;
            match obj.kind {
                ObjType::Commit => {
                    let c = parse_commit(&obj.data)?;
                    stack.push(c.tree);
                    for p in c.parents {
                        stack.push(p);
                    }
                }
                ObjType::Tree => {
                    let entries = parse_tree(&obj.data)?;
                    for e in entries {
                        // Skip gitlink submodules (mode 160000); their commits live in submodule repos.
                        if e.mode != 0o160000 {
                            stack.push(e.oid);
                        }
                    }
                }
                ObjType::Tag => {
                    let tag = parse_tag(&obj.data)?;
                    stack.push(tag.object);
                }
                ObjType::Blob => {}
            }
            dst.write_loose_object(obj.kind, &obj.data)?;
        }
        Ok(())
    }
}

/// Atomically write a ref file using `<path>.lock` (`O_CREAT | O_EXCL`) + `rename`.
pub fn write_ref_atomic(path: &Path, content: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("mkdir ref parent: {e}"))?;
    }
    let mut lock_os = path.as_os_str().to_os_string();
    lock_os.push(".lock");
    let lock_path = PathBuf::from(lock_os);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path)
        .map_err(|e| format!("lock ref {}: {e}", lock_path.display()))?;
    if let Err(e) = file.write_all(content) {
        drop(file);
        let _ = std::fs::remove_file(&lock_path);
        return Err(format!("write ref lock: {e}"));
    }
    drop(file);
    if let Err(e) = std::fs::rename(&lock_path, path) {
        let _ = std::fs::remove_file(&lock_path);
        return Err(format!("rename ref lock: {e}"));
    }
    Ok(())
}

fn find_path_colon(spec: &str) -> Option<usize> {
    let bytes = spec.as_bytes();
    let mut in_brace = false;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'{' {
            in_brace = true;
        } else if b == b'}' {
            in_brace = false;
        } else if b == b':' && !in_brace {
            return Some(i);
        }
    }
    None
}

fn walk_loose_refs(
    dir: &Path,
    prefix: &str,
    out: &mut BTreeMap<String, RefTarget>,
) -> Result<(), String> {
    let rd = std::fs::read_dir(dir).map_err(|e| format!("read_dir refs: {e}"))?;
    for entry in rd.filter_map(|e| e.ok()) {
        let name = match entry.file_name().into_string() {
            Ok(s) => s,
            Err(_) => continue,
        };
        let full_ref = format!("{prefix}/{name}");
        let path = entry.path();
        if path.is_dir() {
            walk_loose_refs(&path, &full_ref, out)?;
        } else if path.is_file() {
            if let Ok(raw) = std::fs::read_to_string(&path) {
                let line = raw.trim();
                if let Some(sym) = line.strip_prefix("ref:") {
                    out.insert(full_ref, RefTarget::Symbolic(sym.trim().to_string()));
                } else if let Some(oid) = Oid::from_hex(line) {
                    out.insert(full_ref, RefTarget::Direct(oid));
                }
            }
        }
    }
    Ok(())
}

fn parse_loose_object(raw: &[u8]) -> Result<GitObject, String> {
    let nul = raw
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| "missing NUL in loose object".to_string())?;
    let header = std::str::from_utf8(&raw[..nul]).map_err(|_| "invalid loose header utf8")?;
    let (kind_str, size_str) = header
        .split_once(' ')
        .ok_or_else(|| "invalid loose header".to_string())?;
    let kind = match kind_str {
        "commit" => ObjType::Commit,
        "tree" => ObjType::Tree,
        "blob" => ObjType::Blob,
        "tag" => ObjType::Tag,
        _ => return Err(format!("unknown object type {kind_str}")),
    };
    let size: usize = size_str
        .parse()
        .map_err(|_| "invalid object size".to_string())?;
    let body = &raw[nul + 1..];
    if body.len() != size {
        return Err("loose object size mismatch".into());
    }
    Ok(GitObject {
        kind,
        data: body.to_vec(),
    })
}

fn read_delta_varint(delta: &[u8], pos: &mut usize) -> Result<usize, String> {
    let mut val = 0usize;
    let mut shift = 0usize;
    loop {
        if *pos >= delta.len() {
            return Err("truncated delta varint".into());
        }
        let b = delta[*pos];
        *pos += 1;
        val |= ((b & 0x7f) as usize) << shift;
        if b & 0x80 == 0 {
            return Ok(val);
        }
        shift += 7;
        if shift >= 63 {
            return Err("delta varint overflow".into());
        }
    }
}

fn apply_delta(base: &[u8], delta: &[u8]) -> Result<Vec<u8>, String> {
    let mut pos = 0usize;
    let src_size = read_delta_varint(delta, &mut pos)?;
    if src_size != base.len() {
        return Err("delta base size mismatch".into());
    }
    let dst_size = read_delta_varint(delta, &mut pos)?;
    if dst_size > 256 * 1024 * 1024 {
        return Err("delta target too large".into());
    }
    let mut out = Vec::with_capacity(dst_size);
    while pos < delta.len() {
        let cmd = delta[pos];
        pos += 1;
        if cmd & 0x80 != 0 {
            let mut cp_off = 0usize;
            let mut cp_size = 0usize;
            if cmd & 0x01 != 0 {
                cp_off |= *delta.get(pos).ok_or("delta eof")? as usize;
                pos += 1;
            }
            if cmd & 0x02 != 0 {
                cp_off |= (*delta.get(pos).ok_or("delta eof")? as usize) << 8;
                pos += 1;
            }
            if cmd & 0x04 != 0 {
                cp_off |= (*delta.get(pos).ok_or("delta eof")? as usize) << 16;
                pos += 1;
            }
            if cmd & 0x08 != 0 {
                cp_off |= (*delta.get(pos).ok_or("delta eof")? as usize) << 24;
                pos += 1;
            }
            if cmd & 0x10 != 0 {
                cp_size |= *delta.get(pos).ok_or("delta eof")? as usize;
                pos += 1;
            }
            if cmd & 0x20 != 0 {
                cp_size |= (*delta.get(pos).ok_or("delta eof")? as usize) << 8;
                pos += 1;
            }
            if cmd & 0x40 != 0 {
                cp_size |= (*delta.get(pos).ok_or("delta eof")? as usize) << 16;
                pos += 1;
            }
            if cp_size == 0 {
                cp_size = 0x10000;
            }
            let end = cp_off.checked_add(cp_size).ok_or("delta copy overflow")?;
            if end > base.len() {
                return Err("delta copy out of range".into());
            }
            out.extend_from_slice(&base[cp_off..end]);
        } else if cmd > 0 {
            let n = cmd as usize;
            let end = pos.checked_add(n).ok_or("delta insert overflow")?;
            if end > delta.len() {
                return Err("delta insert out of range".into());
            }
            out.extend_from_slice(&delta[pos..end]);
            pos = end;
        } else {
            return Err("invalid delta opcode 0".into());
        }
    }
    if out.len() != dst_size {
        return Err("delta result size mismatch".into());
    }
    Ok(out)
}

pub fn parse_tree(data: &[u8]) -> Result<Vec<TreeEntry>, String> {
    let mut entries = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        let sp = data[pos..]
            .iter()
            .position(|&b| b == b' ')
            .ok_or_else(|| "invalid tree entry mode".to_string())?;
        let mode_str = std::str::from_utf8(&data[pos..pos + sp])
            .map_err(|_| "invalid tree mode utf8".to_string())?;
        let mode = u32::from_str_radix(mode_str, 8)
            .map_err(|_| format!("invalid tree mode {mode_str}"))?;
        pos += sp + 1;
        let nul = data[pos..]
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| "invalid tree entry name".to_string())?;
        let name = data[pos..pos + nul].to_vec();
        pos += nul + 1;
        if pos + 20 > data.len() {
            return Err("truncated tree oid".into());
        }
        let mut oid_bytes = [0u8; 20];
        oid_bytes.copy_from_slice(&data[pos..pos + 20]);
        pos += 20;
        entries.push(TreeEntry {
            mode,
            name,
            oid: Oid(oid_bytes),
        });
    }
    Ok(entries)
}

fn parse_signature(line: &str) -> Result<Signature, String> {
    let lt = line
        .find('<')
        .ok_or_else(|| "missing '<' in signature".to_string())?;
    let gt = line[lt + 1..]
        .find('>')
        .map(|i| lt + 1 + i)
        .ok_or_else(|| "missing '>' in signature".to_string())?;
    let name = line[..lt].trim_end().to_string();
    let email = line[lt + 1..gt].to_string();
    let rest = line[gt + 1..].trim();
    let (ts_str, tz_str) = rest
        .split_once(' ')
        .ok_or_else(|| "missing timestamp/tz".to_string())?;
    let timestamp: i64 = ts_str
        .parse()
        .map_err(|_| "invalid signature timestamp".to_string())?;
    Ok(Signature {
        name,
        email,
        timestamp,
        tz: tz_str.trim().to_string(),
    })
}

pub fn parse_commit(data: &[u8]) -> Result<Commit, String> {
    let text = std::str::from_utf8(data).map_err(|_| "non-utf8 commit object".to_string())?;
    let (headers, message) = match text.find("\n\n") {
        Some(idx) => (&text[..idx], text[idx + 2..].to_string()),
        None => (text, String::new()),
    };
    let mut tree: Option<Oid> = None;
    let mut parents = Vec::new();
    let mut author: Option<Signature> = None;
    let mut committer: Option<Signature> = None;
    let mut encoding: Option<String> = None;

    let mut in_continuation = false;
    for line in headers.lines() {
        if line.starts_with(' ') {
            if in_continuation {
                continue;
            }
            continue;
        }
        in_continuation = false;
        if let Some(rest) = line.strip_prefix("tree ") {
            tree = Oid::from_hex(rest.trim());
        } else if let Some(rest) = line.strip_prefix("parent ") {
            if let Some(p) = Oid::from_hex(rest.trim()) {
                parents.push(p);
            }
        } else if let Some(rest) = line.strip_prefix("author ") {
            author = Some(parse_signature(rest)?);
        } else if let Some(rest) = line.strip_prefix("committer ") {
            committer = Some(parse_signature(rest)?);
        } else if let Some(rest) = line.strip_prefix("encoding ") {
            encoding = Some(rest.trim().to_string());
        } else if line.starts_with("gpgsig ") || line.starts_with("mergetag ") {
            in_continuation = true;
        }
    }

    Ok(Commit {
        tree: tree.ok_or_else(|| "commit missing tree".to_string())?,
        parents,
        author: author.ok_or_else(|| "commit missing author".to_string())?,
        committer: committer.ok_or_else(|| "commit missing committer".to_string())?,
        encoding,
        message,
    })
}

pub fn parse_tag(data: &[u8]) -> Result<Tag, String> {
    let text = std::str::from_utf8(data).map_err(|_| "non-utf8 tag".to_string())?;
    let headers = match text.find("\n\n") {
        Some(idx) => &text[..idx],
        None => text,
    };
    let mut object: Option<Oid> = None;
    let mut object_type: Option<ObjType> = None;
    for line in headers.lines() {
        if let Some(rest) = line.strip_prefix("object ") {
            object = Oid::from_hex(rest.trim());
        } else if let Some(rest) = line.strip_prefix("type ") {
            object_type = match rest.trim() {
                "commit" => Some(ObjType::Commit),
                "tree" => Some(ObjType::Tree),
                "blob" => Some(ObjType::Blob),
                "tag" => Some(ObjType::Tag),
                _ => None,
            };
        }
    }
    Ok(Tag {
        object: object.ok_or_else(|| "tag missing object".to_string())?,
        object_type: object_type.ok_or_else(|| "tag missing type".to_string())?,
    })
}
