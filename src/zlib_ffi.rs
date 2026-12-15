//! Runtime `dlopen` bindings for macOS `/usr/lib/libz.1.dylib` (and Linux `libz.so.1`).
//!
//! Normal `rush` binaries NEVER link `libz` at build time (`otool -L` only shows
//! `/usr/lib/libSystem.B.dylib`). `libz` is loaded lazily on first use with
//! `dlopen(..., RTLD_LAZY | RTLD_LOCAL)` so non-git invocations pay zero cost.
//!
//! Exposes both `inflate` (`zlib_decompress`, `zlib_decompress_stream`) and
//! `deflate` (`zlib_compress`, `zlib_compress_level`) so Issue 015 (git writes)
//! can reuse this module directly.

use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void, CStr};
use std::ptr;
use std::sync::OnceLock;

const Z_NO_FLUSH: c_int = 0;
const Z_FINISH: c_int = 4;

const Z_OK: c_int = 0;
const Z_STREAM_END: c_int = 1;
const Z_BUF_ERROR: c_int = -5;

pub const Z_DEFAULT_COMPRESSION: i32 = -1;

/// Exact C ABI layout of `z_stream` from `<zlib.h>`.
#[repr(C)]
struct ZStream {
    next_in: *const u8,
    avail_in: c_uint,
    total_in: c_ulong,

    next_out: *mut u8,
    avail_out: c_uint,
    total_out: c_ulong,

    msg: *const c_char,
    state: *mut c_void,

    zalloc: *const c_void,
    zfree: *const c_void,
    opaque: *mut c_void,

    data_type: c_int,
    adler: c_ulong,
    reserved: c_ulong,
}

impl ZStream {
    fn zeroed() -> Self {
        ZStream {
            next_in: ptr::null(),
            avail_in: 0,
            total_in: 0,
            next_out: ptr::null_mut(),
            avail_out: 0,
            total_out: 0,
            msg: ptr::null(),
            state: ptr::null_mut(),
            zalloc: ptr::null(),
            zfree: ptr::null(),
            opaque: ptr::null_mut(),
            data_type: 0,
            adler: 0,
            reserved: 0,
        }
    }
}

type FnZlibVersion = unsafe extern "C" fn() -> *const c_char;
type FnInflateInit = unsafe extern "C" fn(*mut ZStream, *const c_char, c_int) -> c_int;
type FnInflate = unsafe extern "C" fn(*mut ZStream, c_int) -> c_int;
type FnInflateEnd = unsafe extern "C" fn(*mut ZStream) -> c_int;
type FnDeflateInit = unsafe extern "C" fn(*mut ZStream, c_int, *const c_char, c_int) -> c_int;
type FnDeflate = unsafe extern "C" fn(*mut ZStream, c_int) -> c_int;
type FnDeflateEnd = unsafe extern "C" fn(*mut ZStream) -> c_int;
type FnCompressBound = unsafe extern "C" fn(c_ulong) -> c_ulong;

struct ZlibLib {
    _handle: *mut c_void,
    version: *const c_char,
    inflate_init: FnInflateInit,
    inflate: FnInflate,
    inflate_end: FnInflateEnd,
    deflate_init: FnDeflateInit,
    deflate: FnDeflate,
    deflate_end: FnDeflateEnd,
    compress_bound: FnCompressBound,
}

unsafe impl Send for ZlibLib {}
unsafe impl Sync for ZlibLib {}

static ZLIB_LIB: OnceLock<Result<ZlibLib, String>> = OnceLock::new();

unsafe fn load_sym<T>(handle: *mut c_void, name: &CStr) -> Result<T, String> {
    let ptr = libc::dlsym(handle, name.as_ptr());
    if ptr.is_null() {
        return Err(format!("dlsym failed for {}", name.to_string_lossy()));
    }
    Ok(std::mem::transmute_copy(&ptr))
}

fn zlib_lib() -> Result<&'static ZlibLib, String> {
    ZLIB_LIB
        .get_or_init(|| unsafe {
            let candidates = [
                c"/usr/lib/libz.1.dylib",
                c"libz.1.dylib",
                c"libz.so.1",
                c"libz.so",
            ];
            let mut handle = ptr::null_mut();
            for cand in candidates {
                handle = libc::dlopen(cand.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
                if !handle.is_null() {
                    break;
                }
            }
            if handle.is_null() {
                return Err("dlopen(/usr/lib/libz.1.dylib) failed".into());
            }
            let zlib_version: FnZlibVersion = load_sym(handle, c"zlibVersion")?;
            let version = zlib_version();
            if version.is_null() {
                return Err("zlibVersion returned null".into());
            }
            Ok(ZlibLib {
                _handle: handle,
                version,
                inflate_init: load_sym(handle, c"inflateInit_")?,
                inflate: load_sym(handle, c"inflate")?,
                inflate_end: load_sym(handle, c"inflateEnd")?,
                deflate_init: load_sym(handle, c"deflateInit_")?,
                deflate: load_sym(handle, c"deflate")?,
                deflate_end: load_sym(handle, c"deflateEnd")?,
                compress_bound: load_sym(handle, c"compressBound")?,
            })
        })
        .as_ref()
        .map_err(|e| e.clone())
}

struct InflateGuard<'a> {
    lib: &'a ZlibLib,
    strm: ZStream,
}

impl Drop for InflateGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            (self.lib.inflate_end)(&mut self.strm);
        }
    }
}

struct DeflateGuard<'a> {
    lib: &'a ZlibLib,
    strm: ZStream,
}

impl Drop for DeflateGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            (self.lib.deflate_end)(&mut self.strm);
        }
    }
}

/// Decompress a zlib stream from `input`, returning `(decompressed_bytes, bytes_consumed)`.
///
/// `input` may contain trailing bytes after the zlib stream (as in Git `.pack` files).
/// `size_hint` is an optional expected output size used only for initial buffer sizing.
pub fn zlib_decompress_stream(
    input: &[u8],
    size_hint: Option<usize>,
) -> Result<(Vec<u8>, usize), String> {
    const MAX_DECOMPRESS_BYTES: usize = 256 * 1024 * 1024;
    let lib = zlib_lib()?;
    let mut guard = InflateGuard {
        lib,
        strm: ZStream::zeroed(),
    };

    let init_rc = unsafe {
        (lib.inflate_init)(
            &mut guard.strm,
            lib.version,
            std::mem::size_of::<ZStream>() as c_int,
        )
    };
    if init_rc != Z_OK {
        return Err(format!("inflateInit_ failed ({init_rc})"));
    }

    let initial_cap = size_hint
        .map(|h| h.saturating_add(64).min(16 * 1024 * 1024))
        .unwrap_or_else(|| input.len().saturating_mul(2).clamp(1024, 1024 * 1024));
    let mut out: Vec<u8> = Vec::with_capacity(initial_cap);
    let mut in_pos: usize = 0;

    loop {
        if out.len() >= MAX_DECOMPRESS_BYTES {
            return Err("zlib stream exceeded safety limit".into());
        }
        let avail_in = (input.len() - in_pos).min(u32::MAX as usize);
        guard.strm.next_in = if avail_in == 0 {
            ptr::null()
        } else {
            input[in_pos..].as_ptr()
        };
        guard.strm.avail_in = avail_in as c_uint;

        let spare_needed = if out.capacity() - out.len() < 4096 {
            out.len().clamp(4096, 4 * 1024 * 1024)
        } else {
            0
        };
        if spare_needed > 0 {
            out.reserve(spare_needed);
        }
        let prev_len = out.len();
        let avail_out = (out.capacity() - prev_len).min(u32::MAX as usize);
        guard.strm.next_out = unsafe { out.as_mut_ptr().add(prev_len) };
        guard.strm.avail_out = avail_out as c_uint;

        let before_in = guard.strm.avail_in as usize;
        let before_out = guard.strm.avail_out as usize;
        let rc = unsafe { (lib.inflate)(&mut guard.strm, Z_NO_FLUSH) };
        let consumed_in = before_in - guard.strm.avail_in as usize;
        let produced_out = before_out - guard.strm.avail_out as usize;
        in_pos += consumed_in;
        unsafe {
            out.set_len(prev_len + produced_out);
        }

        match rc {
            Z_STREAM_END => {
                return Ok((out, in_pos));
            }
            Z_OK => {
                if consumed_in == 0 && produced_out == 0 && in_pos == input.len() {
                    return Err("truncated zlib stream".into());
                }
            }
            Z_BUF_ERROR => {
                if produced_out == 0 && in_pos == input.len() && avail_out > 0 {
                    return Err("truncated zlib stream (Z_BUF_ERROR)".into());
                }
            }
            other => {
                return Err(format!("zlib inflate failed ({other})"));
            }
        }
    }
}

/// Decompress an entire zlib-encoded buffer.
pub fn zlib_decompress(input: &[u8]) -> Result<Vec<u8>, String> {
    let (out, _) = zlib_decompress_stream(input, None)?;
    Ok(out)
}

/// Compress `input` with zlib using the given compression level (`-1` = default, `0..=9`).
#[allow(dead_code)]
pub fn zlib_compress_level(input: &[u8], level: i32) -> Result<Vec<u8>, String> {
    let lib = zlib_lib()?;
    let mut guard = DeflateGuard {
        lib,
        strm: ZStream::zeroed(),
    };

    let init_rc = unsafe {
        (lib.deflate_init)(
            &mut guard.strm,
            level as c_int,
            lib.version,
            std::mem::size_of::<ZStream>() as c_int,
        )
    };
    if init_rc != Z_OK {
        return Err(format!("deflateInit_ failed ({init_rc})"));
    }

    let bound = unsafe { (lib.compress_bound)(input.len() as c_ulong) as usize };
    let mut out: Vec<u8> = Vec::with_capacity(bound.max(64));
    let mut in_pos: usize = 0;

    loop {
        let remaining = input.len() - in_pos;
        let chunk_in = remaining.min(u32::MAX as usize);
        let flush = if remaining == chunk_in {
            Z_FINISH
        } else {
            Z_NO_FLUSH
        };
        guard.strm.next_in = if chunk_in == 0 {
            ptr::null()
        } else {
            input[in_pos..].as_ptr()
        };
        guard.strm.avail_in = chunk_in as c_uint;

        if out.capacity() - out.len() < 4096 {
            out.reserve(4096.max(out.len()));
        }
        let prev_len = out.len();
        let avail_out = (out.capacity() - prev_len).min(u32::MAX as usize);
        guard.strm.next_out = unsafe { out.as_mut_ptr().add(prev_len) };
        guard.strm.avail_out = avail_out as c_uint;

        let before_in = guard.strm.avail_in as usize;
        let before_out = guard.strm.avail_out as usize;
        let rc = unsafe { (lib.deflate)(&mut guard.strm, flush) };
        let consumed_in = before_in - guard.strm.avail_in as usize;
        let produced_out = before_out - guard.strm.avail_out as usize;
        in_pos += consumed_in;
        unsafe {
            out.set_len(prev_len + produced_out);
        }

        match rc {
            Z_STREAM_END => return Ok(out),
            Z_OK | Z_BUF_ERROR => continue,
            other => return Err(format!("zlib deflate failed ({other})")),
        }
    }
}

/// Compress `input` with default zlib compression level.
#[allow(dead_code)]
pub fn zlib_compress(input: &[u8]) -> Result<Vec<u8>, String> {
    zlib_compress_level(input, Z_DEFAULT_COMPRESSION)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zlib_roundtrip_and_error_branches() {
        let data = b"hello zlib world! ".repeat(200);
        let comp = zlib_compress(&data).unwrap();
        let (dec, used) = zlib_decompress_stream(&comp, None).unwrap();
        assert_eq!(dec, data);
        assert_eq!(used, comp.len());

        // Empty input compress/decompress
        let c0 = zlib_compress(b"").unwrap();
        let (d0, _) = zlib_decompress_stream(&c0, None).unwrap();
        assert!(d0.is_empty());

        // Invalid level -> deflateInit_ error
        assert!(zlib_compress_level(b"hi", 99).is_err());

        // Truncated & corrupt streams
        assert!(zlib_decompress_stream(&comp[..comp.len() / 2], None).is_err());
        assert!(zlib_decompress_stream(&[0x78, 0x9c], None).is_err());
        assert!(zlib_decompress_stream(&[0x00, 0x01, 0x02, 0x03], None).is_err());
        // Wave V: small size hint & multi-chunk >64KiB compress (`Z_NO_FLUSH`)
        assert!(zlib_decompress_stream(&comp, Some(10)).is_ok());
        let big = b"0123456789abcdef".repeat(6000);
        let cbig = zlib_compress(&big).unwrap();
        let (dbig, _) = zlib_decompress_stream(&cbig, None).unwrap();
        assert_eq!(dbig.len(), big.len());
    }
}
