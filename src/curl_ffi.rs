//! Runtime `dlopen` bindings for macOS `/usr/lib/libcurl.4.dylib` with
//! persistent `curl_multi` HTTP/2 connection pooling.
//!
//! IMPORTANT: Only loaded inside `rush --daemon`. Normal `rush` invocations
//! NEVER link against or `dlopen` `libcurl`.

use std::ffi::{c_char, c_int, c_long, c_void, CStr, CString};
use std::ptr;
use std::sync::OnceLock;

// Exact libcurl ABI constants from macOS SDK `<curl/curl.h>` and `<curl/multi.h>`.
const CURL_GLOBAL_DEFAULT: c_long = 3;

const CURLOPT_WRITEDATA: c_int = 10001;
const CURLOPT_URL: c_int = 10002;
const CURLOPT_READDATA: c_int = 10009;
const CURLOPT_ERRORBUFFER: c_int = 10010;
const CURLOPT_WRITEFUNCTION: c_int = 20011;
const CURLOPT_READFUNCTION: c_int = 20012;
const CURLOPT_POSTFIELDS: c_int = 10015;
const CURLOPT_USERAGENT: c_int = 10018;
const CURLOPT_HTTPHEADER: c_int = 10023;
const CURLOPT_HEADERDATA: c_int = 10029;
const CURLOPT_CUSTOMREQUEST: c_int = 10036;
const CURLOPT_UPLOAD: c_int = 46;
const CURLOPT_FOLLOWLOCATION: c_int = 52;
const CURLOPT_FRESH_CONNECT: c_int = 74;
const CURLOPT_POSTFIELDSIZE: c_int = 60;
const CURLOPT_SSL_VERIFYPEER: c_int = 64;
const CURLOPT_HEADERFUNCTION: c_int = 20079;
const CURLOPT_SSL_VERIFYHOST: c_int = 81;
const CURLOPT_HTTP_VERSION: c_int = 84;
const CURLOPT_NOSIGNAL: c_int = 99;
const CURLOPT_ACCEPT_ENCODING: c_int = 10102;
const CURLOPT_TIMEOUT_MS: c_int = 155;
const CURLOPT_CONNECTTIMEOUT_MS: c_int = 156;
const CURLOPT_PIPEWAIT: c_int = 237;
const CURLOPT_INFILESIZE_LARGE: c_int = 30115;
const CURLOPT_CAINFO_BLOB: c_int = 40309;
const CURL_BLOB_COPY: libc::c_uint = 1;
const CURL_READFUNC_ABORT: libc::size_t = 0x10000000;

const CURLINFO_RESPONSE_CODE: c_int = 0x200002;
const CURLINFO_REDIRECT_URL: c_int = 0x100000 + 31;
const CURL_HTTP_VERSION_2TLS: c_long = 4;

const CURLMOPT_PIPELINING: c_int = 3;
const CURLPIPE_MULTIPLEX: c_long = 2;
const CURLMSG_DONE: c_int = 1;

#[repr(C)]
struct CurlMsg {
    msg: c_int,
    easy_handle: *mut c_void,
    result: c_int, // union { void *whatever; CURLcode result; }
}

type FnGlobalInit = unsafe extern "C" fn(c_long) -> c_int;
type FnEasyInit = unsafe extern "C" fn() -> *mut c_void;
type FnEasyCleanup = unsafe extern "C" fn(*mut c_void);
type FnEasyReset = unsafe extern "C" fn(*mut c_void);
// Variadic C functions MUST be declared variadic (`...`) for ARM64 macOS ABI.
type FnEasySetopt = unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int;
type FnEasyGetinfo = unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int;
type FnEasyStrerror = unsafe extern "C" fn(c_int) -> *const c_char;

type FnMultiInit = unsafe extern "C" fn() -> *mut c_void;
type FnMultiCleanup = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnMultiSetopt = unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int;
type FnMultiAddHandle = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
type FnMultiRemoveHandle = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
type FnMultiPerform = unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int;
type FnMultiWait =
    unsafe extern "C" fn(*mut c_void, *mut c_void, libc::c_uint, c_int, *mut c_int) -> c_int;
type FnMultiInfoRead = unsafe extern "C" fn(*mut c_void, *mut c_int) -> *mut CurlMsg;

type FnSlistAppend = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void;
type FnSlistFreeAll = unsafe extern "C" fn(*mut c_void);

struct CurlLib {
    _handle: *mut c_void,
    easy_init: FnEasyInit,
    easy_cleanup: FnEasyCleanup,
    easy_reset: FnEasyReset,
    easy_setopt: FnEasySetopt,
    easy_getinfo: FnEasyGetinfo,
    easy_strerror: FnEasyStrerror,
    multi_init: FnMultiInit,
    multi_cleanup: FnMultiCleanup,
    multi_setopt: FnMultiSetopt,
    multi_add_handle: FnMultiAddHandle,
    multi_remove_handle: FnMultiRemoveHandle,
    multi_perform: FnMultiPerform,
    multi_wait: FnMultiWait,
    multi_info_read: FnMultiInfoRead,
    slist_append: FnSlistAppend,
    slist_free_all: FnSlistFreeAll,
}

unsafe impl Send for CurlLib {}
unsafe impl Sync for CurlLib {}

static CURL_LIB: OnceLock<Result<CurlLib, String>> = OnceLock::new();

unsafe fn load_sym<T>(handle: *mut c_void, name: &CStr) -> Result<T, String> {
    let ptr = libc::dlsym(handle, name.as_ptr());
    if ptr.is_null() {
        return Err(format!("dlsym failed for {}", name.to_string_lossy()));
    }
    Ok(std::mem::transmute_copy(&ptr))
}

fn curl_lib() -> Result<&'static CurlLib, String> {
    CURL_LIB
        .get_or_init(|| unsafe {
            let candidates = [
                c"/usr/lib/libcurl.4.dylib",
                c"libcurl.4.dylib",
                c"libcurl.so.4",
            ];
            let mut handle = ptr::null_mut();
            for cand in candidates {
                handle = libc::dlopen(cand.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL);
                if !handle.is_null() {
                    break;
                }
            }
            if handle.is_null() {
                return Err("dlopen(/usr/lib/libcurl.4.dylib) failed".into());
            }
            let global_init: FnGlobalInit = load_sym(handle, c"curl_global_init")?;
            let rc = global_init(CURL_GLOBAL_DEFAULT);
            if rc != 0 {
                return Err(format!("curl_global_init failed ({rc})"));
            }
            let lib = CurlLib {
                _handle: handle,
                easy_init: load_sym(handle, c"curl_easy_init")?,
                easy_cleanup: load_sym(handle, c"curl_easy_cleanup")?,
                easy_reset: load_sym(handle, c"curl_easy_reset")?,
                easy_setopt: load_sym(handle, c"curl_easy_setopt")?,
                easy_getinfo: load_sym(handle, c"curl_easy_getinfo")?,
                easy_strerror: load_sym(handle, c"curl_easy_strerror")?,
                multi_init: load_sym(handle, c"curl_multi_init")?,
                multi_cleanup: load_sym(handle, c"curl_multi_cleanup")?,
                multi_setopt: load_sym(handle, c"curl_multi_setopt")?,
                multi_add_handle: load_sym(handle, c"curl_multi_add_handle")?,
                multi_remove_handle: load_sym(handle, c"curl_multi_remove_handle")?,
                multi_perform: load_sym(handle, c"curl_multi_perform")?,
                multi_wait: load_sym(handle, c"curl_multi_wait")?,
                multi_info_read: load_sym(handle, c"curl_multi_info_read")?,
                slist_append: load_sym(handle, c"curl_slist_append")?,
                slist_free_all: load_sym(handle, c"curl_slist_free_all")?,
            };
            Ok(lib)
        })
        .as_ref()
        .map_err(|e| e.clone())
}

/// Redirects followed by [`CurlClient::request`], the same limit as Go's
/// `net/http` client that `gh` and `glab` use.
const MAX_REDIRECTS: usize = 10;

/// Error of [`CurlClient::request`] when a write is redirected to another
/// origin. The write was not sent there.
pub const WRITE_NOT_SENT: &str = "redirect to another host not followed";

/// `(scheme, host, port)` of an absolute `http`/`https` URL. `None` for any
/// other scheme, a URL with user info, or one that does not parse.
pub fn url_origin(url: &str) -> Option<(String, String, u16)> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "https" => 443,
        "http" => 80,
        _ => return None,
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (h, after) = v6.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse().ok()?,
            None if after.is_empty() => default_port,
            None => return None,
        };
        (format!("[{}]", h.to_ascii_lowercase()), port)
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_ascii_lowercase(), p.parse().ok()?),
            None => (authority.to_ascii_lowercase(), default_port),
        }
    };
    if host.is_empty() {
        return None;
    }
    Some((scheme, host.trim_end_matches('.').to_string(), port))
}

/// True when both URLs parse and share scheme, host and port.
pub fn same_origin(a: &str, b: &str) -> bool {
    matches!((url_origin(a), url_origin(b)), (Some(x), Some(y)) if x == y)
}

fn header_named(h: &str, name: &str) -> bool {
    h.split_once(':')
        .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(name))
}

pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Per-worker persistent `curl_multi` + reusable `CURL*` easy handle.
/// Keeps HTTP/2 TLS connections alive in `curl_multi`'s connection pool.
pub struct CurlClient {
    lib: &'static CurlLib,
    multi: *mut c_void,
    easy: *mut c_void,
    /// Set while a `gh` / `glab` write command runs.
    writing: bool,
    /// A write of that command may have taken effect.
    may_have_written: bool,
}

impl Drop for CurlClient {
    fn drop(&mut self) {
        unsafe {
            if !self.easy.is_null() {
                (self.lib.easy_cleanup)(self.easy);
                self.easy = ptr::null_mut();
            }
            if !self.multi.is_null() {
                (self.lib.multi_cleanup)(self.multi);
                self.multi = ptr::null_mut();
            }
        }
    }
}

#[repr(C)]
struct CurlBlob {
    data: *const c_void,
    len: usize,
    flags: libc::c_uint,
}

pub(crate) struct ApiOptions<'a> {
    pub max_bytes: usize,
    pub timeout_ms: u32,
    pub ca_pem: Option<&'a str>,
}

pub(crate) struct StreamOptions {
    pub max_bytes: usize,
    pub timeout_ms: Option<u32>,
}

pub(crate) type StreamChunkFn<'a> =
    &'a mut dyn FnMut(u16, &[(String, String)], &[u8]) -> Result<bool, String>;

struct Body {
    data: Vec<u8>,
    limit: usize,
}

struct ReadState<'a> {
    reader: &'a mut dyn std::io::Read,
}

unsafe extern "C" fn read_cb(
    ptr: *mut u8,
    size: libc::size_t,
    nmemb: libc::size_t,
    userdata: *mut c_void,
) -> libc::size_t {
    let total = size.saturating_mul(nmemb);
    if total == 0 || ptr.is_null() || userdata.is_null() {
        return 0;
    }
    let state = &mut *(userdata as *mut ReadState<'_>);
    let slice = std::slice::from_raw_parts_mut(ptr, total);
    match state.reader.read(slice) {
        Ok(n) => n,
        Err(_) => CURL_READFUNC_ABORT,
    }
}

struct StreamWriteState<'a> {
    lib: &'static CurlLib,
    easy: *mut c_void,
    headers: *const Vec<(String, String)>,
    body: Vec<u8>,
    limit: usize,
    streamed: bool,
    error: Option<String>,
    on_chunk: StreamChunkFn<'a>,
}

unsafe extern "C" fn stream_write_cb(
    ptr: *const u8,
    size: libc::size_t,
    nmemb: libc::size_t,
    userdata: *mut c_void,
) -> libc::size_t {
    let total = size.saturating_mul(nmemb);
    if total == 0 || ptr.is_null() || userdata.is_null() {
        return total;
    }
    let state = &mut *(userdata as *mut StreamWriteState<'_>);
    let slice = std::slice::from_raw_parts(ptr, total);
    let mut status_code: c_long = 0;
    (state.lib.easy_getinfo)(
        state.easy,
        CURLINFO_RESPONSE_CODE,
        &mut status_code as *mut c_long,
    );
    let status = status_code.clamp(0, 999) as u16;
    let headers = &*state.headers;
    match (state.on_chunk)(status, headers, slice) {
        Ok(true) => {
            state.streamed = true;
            total
        }
        Ok(false) => {
            if total > state.limit.saturating_sub(state.body.len()) {
                state.error = Some("response exceeds memory buffer limit".into());
                return 0;
            }
            state.body.extend_from_slice(slice);
            total
        }
        Err(msg) => {
            state.error = Some(msg);
            0
        }
    }
}

unsafe extern "C" fn write_cb(
    ptr: *const u8,
    size: libc::size_t,
    nmemb: libc::size_t,
    userdata: *mut c_void,
) -> libc::size_t {
    let total = size.saturating_mul(nmemb);
    if total == 0 || ptr.is_null() || userdata.is_null() {
        return total;
    }
    let body = &mut *(userdata as *mut Body);
    let buf = &mut body.data;
    if total > body.limit.saturating_sub(buf.len()) {
        return 0;
    }
    let slice = std::slice::from_raw_parts(ptr, total);
    buf.extend_from_slice(slice);
    total
}

unsafe extern "C" fn header_cb(
    ptr: *const u8,
    size: libc::size_t,
    nmemb: libc::size_t,
    userdata: *mut c_void,
) -> libc::size_t {
    let total = size.saturating_mul(nmemb);
    if total == 0 || ptr.is_null() || userdata.is_null() {
        return total;
    }
    let headers = &mut *(userdata as *mut Vec<(String, String)>);
    let slice = std::slice::from_raw_parts(ptr, total);
    if let Ok(line) = std::str::from_utf8(slice) {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.starts_with("HTTP/") {
            // Reset headers on redirect so final response headers are clean
            headers.clear();
        } else if let Some((k, v)) = trimmed.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    total
}

impl CurlClient {
    pub fn new() -> Result<Self, String> {
        let lib = curl_lib()?;
        unsafe {
            let multi = (lib.multi_init)();
            if multi.is_null() {
                return Err("curl_multi_init failed".into());
            }
            let _ = (lib.multi_setopt)(multi, CURLMOPT_PIPELINING, CURLPIPE_MULTIPLEX);
            let easy = (lib.easy_init)();
            if easy.is_null() {
                (lib.multi_cleanup)(multi);
                return Err("curl_easy_init failed".into());
            }
            Ok(CurlClient {
                lib,
                multi,
                easy,
                writing: false,
                may_have_written: false,
            })
        }
    }

    /// Start a write command: until [`Self::end_write`], a request other than
    /// `GET` / `HEAD` uses a new connection, because libcurl sends a request
    /// again when a reused connection closes without an answer.
    pub fn begin_write(&mut self) {
        self.writing = true;
        self.may_have_written = false;
    }

    /// End a write command. True when one of its writes may have taken effect.
    pub fn end_write(&mut self) -> bool {
        self.writing = false;
        std::mem::take(&mut self.may_have_written)
    }

    pub fn request(
        &mut self,
        method: &str,
        url: &str,
        req_headers: &[String],
        req_body: Option<&[u8]>,
    ) -> Result<HttpResponse, String> {
        // Redirects are followed here, not by libcurl: libcurl keeps sending
        // custom headers (such as `PRIVATE-TOKEN`) to the next host. A 303
        // turns a write into a GET; 301/302/307/308 keep the method and body,
        // as libcurl did with a custom method (a renamed repository answers
        // writes with 301). Another origin gets no credentials or caller
        // headers, and a write is not sent there.
        let mut method = method.to_string();
        let mut url = url.to_string();
        let mut headers = req_headers.to_vec();
        let mut body = req_body;
        for _ in 0..=MAX_REDIRECTS {
            let write = self.writing && method != "GET" && method != "HEAD";
            let result = self.transfer_raw(&method, &url, &headers, body, None);
            // A client error or a redirect says that nothing was applied.
            if write {
                self.may_have_written |= match &result {
                    Ok((resp, _)) => matches!(resp.status, 200..=299 | 303 | 500..),
                    Err(_) => true,
                };
            }
            let (resp, next) = result?;
            let Some(next) = next.filter(|_| matches!(resp.status, 301 | 302 | 303 | 307 | 308))
            else {
                return Ok(resp);
            };
            if url_origin(&next).is_none() {
                return Err("redirect to an unsupported location".into());
            }
            if resp.status == 303 && method != "GET" && method != "HEAD" {
                method = "GET".into();
                body = None;
                headers.retain(|h| !header_named(h, "content-type"));
            }
            if !same_origin(&url, &next) {
                if method != "GET" && method != "HEAD" {
                    return Err(WRITE_NOT_SENT.into());
                }
                headers.retain(|h| {
                    header_named(h, "accept") || header_named(h, "x-github-api-version")
                });
            }
            url = next;
        }
        Err("too many redirects".into())
    }

    /// Bounded read of a single API origin. Do not follow a redirect with
    /// credentials or a caller-selected billing project.
    pub fn api_get(
        &mut self,
        url: &str,
        headers: &[String],
        options: ApiOptions<'_>,
    ) -> Result<HttpResponse, String> {
        self.api_request("GET", url, headers, None, options)
    }

    /// Bounded single-origin API request (`GET`/`POST`/`PUT`/`PATCH`/`DELETE`).
    /// Never follows redirects. Non-GET requests always use a fresh connection
    /// so libcurl never retries on a stale keep-alive socket.
    pub fn api_request(
        &mut self,
        method: &str,
        url: &str,
        headers: &[String],
        body: Option<&[u8]>,
        options: ApiOptions<'_>,
    ) -> Result<HttpResponse, String> {
        if !matches!(method, "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
            return Err(format!("unsupported API method: {method}"));
        }
        if headers.iter().any(|h| h.chars().any(char::is_control)) {
            return Err("invalid API header".into());
        }
        let is_write = method != "GET";
        if is_write {
            self.begin_write();
        }
        let res = self.transfer(method, url, headers, body, Some(options));
        if is_write {
            self.end_write();
        }
        res
    }

    /// Streams a request body of known `content_length` directly from `reader`
    /// (O(64 KiB) RAM) on a fresh connection, never following redirects.
    pub fn api_upload_stream(
        &mut self,
        method: &str,
        url: &str,
        req_headers: &[String],
        reader: &mut dyn std::io::Read,
        content_length: u64,
        options: StreamOptions,
    ) -> Result<HttpResponse, String> {
        if !matches!(method, "POST" | "PUT" | "PATCH") {
            return Err(format!("unsupported upload method: {method}"));
        }
        if req_headers.iter().any(|h| h.chars().any(char::is_control)) {
            return Err("invalid API header".into());
        }
        let c_url = CString::new(url).map_err(|_| "invalid url".to_string())?;
        let c_method = CString::new(method).map_err(|_| "invalid method".to_string())?;
        let c_ua = CString::new("rush-gh/0.1").unwrap();
        let c_enc = CString::new("").unwrap();

        let mut body_buf = Body {
            data: Vec::with_capacity(4096),
            limit: options.max_bytes,
        };
        let mut read_state = ReadState { reader };
        let mut resp_headers: Vec<(String, String)> = Vec::new();
        let mut errbuf = [0u8; 256];

        unsafe {
            (self.lib.easy_reset)(self.easy);
            (self.lib.easy_setopt)(self.easy, CURLOPT_URL, c_url.as_ptr());
            (self.lib.easy_setopt)(self.easy, CURLOPT_CUSTOMREQUEST, c_method.as_ptr());
            (self.lib.easy_setopt)(self.easy, CURLOPT_UPLOAD, 1 as c_long);
            (self.lib.easy_setopt)(
                self.easy,
                CURLOPT_INFILESIZE_LARGE,
                content_length as libc::off_t,
            );
            let read_fn: unsafe extern "C" fn(
                *mut u8,
                libc::size_t,
                libc::size_t,
                *mut c_void,
            ) -> libc::size_t = read_cb;
            (self.lib.easy_setopt)(self.easy, CURLOPT_READFUNCTION, read_fn);
            (self.lib.easy_setopt)(
                self.easy,
                CURLOPT_READDATA,
                &mut read_state as *mut ReadState<'_> as *mut c_void,
            );
            (self.lib.easy_setopt)(self.easy, CURLOPT_USERAGENT, c_ua.as_ptr());
            (self.lib.easy_setopt)(self.easy, CURLOPT_ACCEPT_ENCODING, c_enc.as_ptr());
            (self.lib.easy_setopt)(self.easy, CURLOPT_HTTP_VERSION, CURL_HTTP_VERSION_2TLS);
            (self.lib.easy_setopt)(self.easy, CURLOPT_PIPEWAIT, 1 as c_long);
            (self.lib.easy_setopt)(self.easy, CURLOPT_FOLLOWLOCATION, 0 as c_long);
            (self.lib.easy_setopt)(self.easy, CURLOPT_FRESH_CONNECT, 1 as c_long);
            (self.lib.easy_setopt)(self.easy, CURLOPT_NOSIGNAL, 1 as c_long);
            (self.lib.easy_setopt)(self.easy, CURLOPT_SSL_VERIFYPEER, 1 as c_long);
            (self.lib.easy_setopt)(self.easy, CURLOPT_SSL_VERIFYHOST, 2 as c_long);
            (self.lib.easy_setopt)(self.easy, CURLOPT_CONNECTTIMEOUT_MS, 10_000 as c_long);
            if let Some(ms) = options.timeout_ms {
                (self.lib.easy_setopt)(self.easy, CURLOPT_TIMEOUT_MS, ms as c_long);
            }
            (self.lib.easy_setopt)(self.easy, CURLOPT_ERRORBUFFER, errbuf.as_mut_ptr());

            let write_fn: unsafe extern "C" fn(
                *const u8,
                libc::size_t,
                libc::size_t,
                *mut c_void,
            ) -> libc::size_t = write_cb;
            let header_fn: unsafe extern "C" fn(
                *const u8,
                libc::size_t,
                libc::size_t,
                *mut c_void,
            ) -> libc::size_t = header_cb;
            (self.lib.easy_setopt)(self.easy, CURLOPT_WRITEFUNCTION, write_fn);
            (self.lib.easy_setopt)(
                self.easy,
                CURLOPT_WRITEDATA,
                &mut body_buf as *mut Body as *mut c_void,
            );
            (self.lib.easy_setopt)(self.easy, CURLOPT_HEADERFUNCTION, header_fn);
            (self.lib.easy_setopt)(
                self.easy,
                CURLOPT_HEADERDATA,
                &mut resp_headers as *mut Vec<(String, String)> as *mut c_void,
            );

            let mut slist: *mut c_void = ptr::null_mut();
            let mut c_hdrs: Vec<CString> = Vec::with_capacity(req_headers.len() + 1);
            let mut has_expect = false;
            for h in req_headers {
                if h.split_once(':')
                    .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case("expect"))
                {
                    has_expect = true;
                }
                if let Ok(ch) = CString::new(h.as_str()) {
                    slist = (self.lib.slist_append)(slist, ch.as_ptr());
                    c_hdrs.push(ch);
                }
            }
            if !has_expect {
                let ch = CString::new("Expect:").unwrap();
                slist = (self.lib.slist_append)(slist, ch.as_ptr());
                c_hdrs.push(ch);
            }
            if !slist.is_null() {
                (self.lib.easy_setopt)(self.easy, CURLOPT_HTTPHEADER, slist);
            }

            let res = self.run_multi(&mut errbuf);
            if !slist.is_null() {
                (self.lib.slist_free_all)(slist);
            }
            drop(c_hdrs);
            let status = res?;
            Ok(HttpResponse {
                status,
                headers: resp_headers,
                body: body_buf.data,
            })
        }
    }

    /// Streams a GET response to `on_chunk` without buffering binary downloads
    /// in memory. Never follows redirects.
    pub fn api_get_stream(
        &mut self,
        url: &str,
        req_headers: &[String],
        options: StreamOptions,
        on_chunk: StreamChunkFn<'_>,
    ) -> Result<(HttpResponse, bool), String> {
        if req_headers.iter().any(|h| h.chars().any(char::is_control)) {
            return Err("invalid API header".into());
        }
        let c_url = CString::new(url).map_err(|_| "invalid url".to_string())?;
        let c_method = CString::new("GET").unwrap();
        let c_ua = CString::new("rush-gh/0.1").unwrap();
        let c_enc = CString::new("").unwrap();

        let mut resp_headers: Vec<(String, String)> = Vec::new();
        let mut write_state = StreamWriteState {
            lib: self.lib,
            easy: self.easy,
            headers: &resp_headers as *const _,
            body: Vec::with_capacity(4096),
            limit: options.max_bytes,
            streamed: false,
            error: None,
            on_chunk,
        };
        let mut errbuf = [0u8; 256];

        unsafe {
            (self.lib.easy_reset)(self.easy);
            (self.lib.easy_setopt)(self.easy, CURLOPT_URL, c_url.as_ptr());
            (self.lib.easy_setopt)(self.easy, CURLOPT_CUSTOMREQUEST, c_method.as_ptr());
            (self.lib.easy_setopt)(self.easy, CURLOPT_USERAGENT, c_ua.as_ptr());
            (self.lib.easy_setopt)(self.easy, CURLOPT_ACCEPT_ENCODING, c_enc.as_ptr());
            (self.lib.easy_setopt)(self.easy, CURLOPT_HTTP_VERSION, CURL_HTTP_VERSION_2TLS);
            (self.lib.easy_setopt)(self.easy, CURLOPT_PIPEWAIT, 1 as c_long);
            (self.lib.easy_setopt)(self.easy, CURLOPT_FOLLOWLOCATION, 0 as c_long);
            (self.lib.easy_setopt)(self.easy, CURLOPT_NOSIGNAL, 1 as c_long);
            (self.lib.easy_setopt)(self.easy, CURLOPT_SSL_VERIFYPEER, 1 as c_long);
            (self.lib.easy_setopt)(self.easy, CURLOPT_SSL_VERIFYHOST, 2 as c_long);
            (self.lib.easy_setopt)(self.easy, CURLOPT_CONNECTTIMEOUT_MS, 10_000 as c_long);
            if let Some(ms) = options.timeout_ms {
                (self.lib.easy_setopt)(self.easy, CURLOPT_TIMEOUT_MS, ms as c_long);
            }
            (self.lib.easy_setopt)(self.easy, CURLOPT_ERRORBUFFER, errbuf.as_mut_ptr());

            let write_fn: unsafe extern "C" fn(
                *const u8,
                libc::size_t,
                libc::size_t,
                *mut c_void,
            ) -> libc::size_t = stream_write_cb;
            let header_fn: unsafe extern "C" fn(
                *const u8,
                libc::size_t,
                libc::size_t,
                *mut c_void,
            ) -> libc::size_t = header_cb;
            (self.lib.easy_setopt)(self.easy, CURLOPT_WRITEFUNCTION, write_fn);
            (self.lib.easy_setopt)(
                self.easy,
                CURLOPT_WRITEDATA,
                &mut write_state as *mut StreamWriteState<'_> as *mut c_void,
            );
            (self.lib.easy_setopt)(self.easy, CURLOPT_HEADERFUNCTION, header_fn);
            (self.lib.easy_setopt)(
                self.easy,
                CURLOPT_HEADERDATA,
                &mut resp_headers as *mut Vec<(String, String)> as *mut c_void,
            );

            let mut slist: *mut c_void = ptr::null_mut();
            let mut c_hdrs: Vec<CString> = Vec::with_capacity(req_headers.len());
            for h in req_headers {
                if let Ok(ch) = CString::new(h.as_str()) {
                    slist = (self.lib.slist_append)(slist, ch.as_ptr());
                    c_hdrs.push(ch);
                }
            }
            if !slist.is_null() {
                (self.lib.easy_setopt)(self.easy, CURLOPT_HTTPHEADER, slist);
            }

            let res = self.run_multi(&mut errbuf);
            if !slist.is_null() {
                (self.lib.slist_free_all)(slist);
            }
            drop(c_hdrs);
            if let Some(err) = write_state.error.take() {
                return Err(err);
            }
            let status = res?;
            Ok((
                HttpResponse {
                    status,
                    headers: resp_headers,
                    body: write_state.body,
                },
                write_state.streamed,
            ))
        }
    }

    unsafe fn run_multi(&mut self, errbuf: &mut [u8; 256]) -> Result<u16, String> {
        let add_rc = (self.lib.multi_add_handle)(self.multi, self.easy);
        if add_rc != 0 {
            return Err(format!("curl_multi_add_handle failed ({add_rc})"));
        }
        let mut still_running: c_int = 1;
        let mut transfer_rc: c_int = 0;
        while still_running > 0 {
            let mrc = (self.lib.multi_perform)(self.multi, &mut still_running);
            if mrc != 0 {
                transfer_rc = -1;
                break;
            }
            if still_running > 0 {
                let mut numfds: c_int = 0;
                let wrc = (self.lib.multi_wait)(self.multi, ptr::null_mut(), 0, 250, &mut numfds);
                if wrc != 0 {
                    transfer_rc = -1;
                    break;
                }
            }
        }
        let mut msgs_left: c_int = 0;
        loop {
            let msg = (self.lib.multi_info_read)(self.multi, &mut msgs_left);
            if msg.is_null() {
                break;
            }
            if (*msg).msg == CURLMSG_DONE && (*msg).easy_handle == self.easy {
                transfer_rc = (*msg).result;
            }
        }
        let mut status_code: c_long = 0;
        if transfer_rc == 0 {
            (self.lib.easy_getinfo)(
                self.easy,
                CURLINFO_RESPONSE_CODE,
                &mut status_code as *mut c_long,
            );
        }
        let _ = (self.lib.multi_remove_handle)(self.multi, self.easy);
        if transfer_rc != 0 {
            let msg = if errbuf[0] != 0 {
                let end = errbuf.iter().position(|&b| b == 0).unwrap_or(errbuf.len());
                String::from_utf8_lossy(&errbuf[..end]).into_owned()
            } else if transfer_rc > 0 {
                let p = (self.lib.easy_strerror)(transfer_rc);
                if p.is_null() {
                    format!("curl error {transfer_rc}")
                } else {
                    CStr::from_ptr(p).to_string_lossy().into_owned()
                }
            } else {
                "curl multi transfer error".to_string()
            };
            return Err(crate::ipc::redact_secrets(&msg));
        }
        Ok(status_code.clamp(0, 999) as u16)
    }

    /// Cloud Logging's read operation is a POST with the filter in the
    /// request body. Neither the action nor its target comes from RPC input.
    pub fn list_log_entries(
        &mut self,
        base: &str,
        headers: &[String],
        body: &[u8],
        options: ApiOptions<'_>,
    ) -> Result<HttpResponse, String> {
        if (base != "https://logging.googleapis.com" && !crate::google::http::loopback(base))
            || headers.iter().any(|h| h.chars().any(char::is_control))
        {
            return Err("invalid Logging endpoint or header".into());
        }
        let mut headers = headers.to_vec();
        headers.push("Content-Type: application/json".into());
        self.transfer(
            "POST",
            &format!("{base}/v2/entries:list?alt=json"),
            &headers,
            Some(body),
            Some(options),
        )
    }

    fn transfer(
        &mut self,
        method: &str,
        url: &str,
        req_headers: &[String],
        req_body: Option<&[u8]>,
        api: Option<ApiOptions<'_>>,
    ) -> Result<HttpResponse, String> {
        self.transfer_raw(method, url, req_headers, req_body, api)
            .map(|(resp, _)| resp)
    }

    /// One HTTP exchange; libcurl never follows a redirect. Also returns the
    /// absolute URL of a `Location` header, if any.
    fn transfer_raw(
        &mut self,
        method: &str,
        url: &str,
        req_headers: &[String],
        req_body: Option<&[u8]>,
        api: Option<ApiOptions<'_>>,
    ) -> Result<(HttpResponse, Option<String>), String> {
        let c_url = CString::new(url).map_err(|_| "invalid url".to_string())?;
        let c_method = CString::new(method).map_err(|_| "invalid method".to_string())?;
        let c_ua = CString::new("rush-gh/0.1").unwrap();
        let c_enc = CString::new("").unwrap();

        let mut body_buf = Body {
            data: Vec::with_capacity(4096),
            limit: api.as_ref().map_or(usize::MAX, |a| a.max_bytes),
        };
        let mut resp_headers: Vec<(String, String)> = Vec::new();
        let mut errbuf = [0u8; 256];

        unsafe {
            (self.lib.easy_reset)(self.easy);
            let timeout = api
                .as_ref()
                .map_or(30_000, |v| v.timeout_ms.clamp(1, 30000));
            if let Some(ca) = api.and_then(|a| a.ca_pem) {
                // libcurl copies the PEM at setopt. Never disable peer or
                // hostname verification if the backend lacks blob support.
                let blob = CurlBlob {
                    data: ca.as_ptr().cast(),
                    len: ca.len(),
                    flags: CURL_BLOB_COPY,
                };
                if (self.lib.easy_setopt)(self.easy, CURLOPT_CAINFO_BLOB, &blob as *const CurlBlob)
                    != 0
                {
                    return Err("custom CA is not supported by libcurl".into());
                }
            }

            (self.lib.easy_setopt)(self.easy, CURLOPT_URL, c_url.as_ptr());
            (self.lib.easy_setopt)(self.easy, CURLOPT_CUSTOMREQUEST, c_method.as_ptr());
            (self.lib.easy_setopt)(self.easy, CURLOPT_USERAGENT, c_ua.as_ptr());
            (self.lib.easy_setopt)(self.easy, CURLOPT_ACCEPT_ENCODING, c_enc.as_ptr());
            (self.lib.easy_setopt)(self.easy, CURLOPT_HTTP_VERSION, CURL_HTTP_VERSION_2TLS);
            (self.lib.easy_setopt)(self.easy, CURLOPT_PIPEWAIT, 1 as c_long);
            (self.lib.easy_setopt)(self.easy, CURLOPT_FOLLOWLOCATION, 0 as c_long);
            if self.writing && method != "GET" && method != "HEAD" {
                (self.lib.easy_setopt)(self.easy, CURLOPT_FRESH_CONNECT, 1 as c_long);
            }
            (self.lib.easy_setopt)(self.easy, CURLOPT_NOSIGNAL, 1 as c_long);
            (self.lib.easy_setopt)(self.easy, CURLOPT_SSL_VERIFYPEER, 1 as c_long);
            (self.lib.easy_setopt)(self.easy, CURLOPT_SSL_VERIFYHOST, 2 as c_long);
            (self.lib.easy_setopt)(self.easy, CURLOPT_CONNECTTIMEOUT_MS, 10_000 as c_long);
            (self.lib.easy_setopt)(self.easy, CURLOPT_TIMEOUT_MS, timeout as c_long);
            (self.lib.easy_setopt)(self.easy, CURLOPT_ERRORBUFFER, errbuf.as_mut_ptr());

            let write_fn: unsafe extern "C" fn(
                *const u8,
                libc::size_t,
                libc::size_t,
                *mut c_void,
            ) -> libc::size_t = write_cb;
            let header_fn: unsafe extern "C" fn(
                *const u8,
                libc::size_t,
                libc::size_t,
                *mut c_void,
            ) -> libc::size_t = header_cb;

            (self.lib.easy_setopt)(self.easy, CURLOPT_WRITEFUNCTION, write_fn);
            (self.lib.easy_setopt)(
                self.easy,
                CURLOPT_WRITEDATA,
                &mut body_buf as *mut Body as *mut c_void,
            );
            (self.lib.easy_setopt)(self.easy, CURLOPT_HEADERFUNCTION, header_fn);
            (self.lib.easy_setopt)(
                self.easy,
                CURLOPT_HEADERDATA,
                &mut resp_headers as *mut Vec<(String, String)> as *mut c_void,
            );

            let has_body = req_body.is_some();
            if let Some(b) = req_body {
                (self.lib.easy_setopt)(self.easy, CURLOPT_POSTFIELDSIZE, b.len() as c_long);
                let ptr = if b.is_empty() {
                    b"".as_ptr() as *const c_void
                } else {
                    b.as_ptr() as *const c_void
                };
                (self.lib.easy_setopt)(self.easy, CURLOPT_POSTFIELDS, ptr);
            } else if matches!(method, "POST" | "PUT" | "PATCH") {
                (self.lib.easy_setopt)(self.easy, CURLOPT_POSTFIELDSIZE, 0 as c_long);
                (self.lib.easy_setopt)(
                    self.easy,
                    CURLOPT_POSTFIELDS,
                    b"".as_ptr() as *const c_void,
                );
            }

            let mut slist: *mut c_void = ptr::null_mut();
            let mut c_hdrs: Vec<CString> = Vec::with_capacity(req_headers.len() + 1);
            let mut has_expect = false;
            for h in req_headers {
                if h.split_once(':')
                    .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case("expect"))
                {
                    has_expect = true;
                }
                if let Ok(ch) = CString::new(h.as_str()) {
                    slist = (self.lib.slist_append)(slist, ch.as_ptr());
                    c_hdrs.push(ch);
                }
            }
            // Disable libcurl's `Expect: 100-continue` on write requests so HTTP/1.1
            // servers (including localhost mocks) never stall waiting for 100 Continue.
            if (has_body || matches!(method, "POST" | "PUT" | "PATCH")) && !has_expect {
                let ch = CString::new("Expect:").unwrap();
                slist = (self.lib.slist_append)(slist, ch.as_ptr());
                c_hdrs.push(ch);
            }
            if !slist.is_null() {
                (self.lib.easy_setopt)(self.easy, CURLOPT_HTTPHEADER, slist);
            }

            let add_rc = (self.lib.multi_add_handle)(self.multi, self.easy);
            if add_rc != 0 {
                if !slist.is_null() {
                    (self.lib.slist_free_all)(slist);
                }
                return Err(format!("curl_multi_add_handle failed ({add_rc})"));
            }

            let mut still_running: c_int = 1;
            let mut transfer_rc: c_int = 0;

            while still_running > 0 {
                let mrc = (self.lib.multi_perform)(self.multi, &mut still_running);
                if mrc != 0 {
                    transfer_rc = -1;
                    break;
                }
                if still_running > 0 {
                    let mut numfds: c_int = 0;
                    let wrc =
                        (self.lib.multi_wait)(self.multi, ptr::null_mut(), 0, 250, &mut numfds);
                    if wrc != 0 {
                        transfer_rc = -1;
                        break;
                    }
                }
            }

            let mut msgs_left: c_int = 0;
            loop {
                let msg = (self.lib.multi_info_read)(self.multi, &mut msgs_left);
                if msg.is_null() {
                    break;
                }
                if (*msg).msg == CURLMSG_DONE && (*msg).easy_handle == self.easy {
                    transfer_rc = (*msg).result;
                }
            }

            let mut status_code: c_long = 0;
            let mut location: Option<String> = None;
            if transfer_rc == 0 {
                (self.lib.easy_getinfo)(
                    self.easy,
                    CURLINFO_RESPONSE_CODE,
                    &mut status_code as *mut c_long,
                );
                let mut p: *const c_char = ptr::null();
                if (self.lib.easy_getinfo)(
                    self.easy,
                    CURLINFO_REDIRECT_URL,
                    &mut p as *mut *const c_char,
                ) == 0
                    && !p.is_null()
                {
                    location = Some(CStr::from_ptr(p).to_string_lossy().into_owned());
                }
            }

            let _ = (self.lib.multi_remove_handle)(self.multi, self.easy);
            if !slist.is_null() {
                (self.lib.slist_free_all)(slist);
            }
            drop(c_hdrs);

            if transfer_rc != 0 {
                let msg = if errbuf[0] != 0 {
                    let end = errbuf.iter().position(|&b| b == 0).unwrap_or(errbuf.len());
                    String::from_utf8_lossy(&errbuf[..end]).into_owned()
                } else if transfer_rc > 0 {
                    let p = (self.lib.easy_strerror)(transfer_rc);
                    if p.is_null() {
                        format!("curl error {transfer_rc}")
                    } else {
                        CStr::from_ptr(p).to_string_lossy().into_owned()
                    }
                } else {
                    "curl multi transfer error".to_string()
                };
                return Err(crate::ipc::redact_secrets(&msg));
            }

            Ok((
                HttpResponse {
                    status: status_code.clamp(0, 999) as u16,
                    headers: resp_headers,
                    body: body_buf.data,
                },
                location,
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    fn spawn_test_server(expected_requests: usize) -> (String, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let base = format!("http://127.0.0.1:{}", addr.port());
        let handle = thread::spawn(move || {
            for _ in 0..expected_requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("");
                let path = parts.next().unwrap_or("/");
                if path == "/delayed" {
                    thread::sleep(std::time::Duration::from_millis(250));
                }
                let resp = if path == "/redirect" {
                    format!(
                        "HTTP/1.1 302 Found\r\nX-Old: dropme\r\nLocation: http://127.0.0.1:{}/final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        addr.port()
                    )
                } else if path == "/final" {
                    "HTTP/1.1 200 OK\r\nX-Final: yes\r\nContent-Length: 5\r\nConnection: close\r\n\r\nfinal"
                        .to_string()
                } else if path == "/echo" {
                    let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                    let out = format!("{method}:{body}");
                    format!(
                        "HTTP/1.1 201 Created\r\nX-Method: {method}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                        out.len()
                    )
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnope"
                        .to_string()
                };
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        (base, handle)
    }

    #[test]
    fn credentialed_get_enforces_limits_and_resets_the_handle() {
        let (base, server) = spawn_test_server(4);
        let mut client = CurlClient::new().unwrap();
        let opts = |max_bytes, timeout_ms| ApiOptions {
            max_bytes,
            timeout_ms,
            ca_pem: None,
        };
        for header in [
            "Authorization: Bearer bad\nvalue",
            "X-Goog-User-Project: a\rb",
            "Test: x\0",
        ] {
            assert_eq!(
                client
                    .api_get(&base, &[header.into()], opts(1, 1000))
                    .err()
                    .as_deref(),
                Some("invalid API header")
            );
        }
        let headers = ["Authorization: Bearer test".into()];
        let r = client
            .api_get(&format!("{base}/redirect"), &headers, opts(16, 3000))
            .unwrap();
        assert_eq!(r.status, 302);
        assert!(r.body.is_empty());
        assert!(client
            .api_get(&format!("{base}/final"), &headers, opts(4, 3000))
            .is_err());
        let ok = client
            .api_get(&format!("{base}/final"), &[], opts(5, 3000))
            .unwrap();
        assert_eq!(ok.body, b"final");
        let err = client
            .api_get(&format!("{base}/delayed"), &headers, opts(5, 100))
            .err()
            .unwrap();
        assert!(!err.contains("Bearer test"));
        server.join().unwrap();
    }

    #[test]
    fn curl_client_get_post_patch_redirect_and_errors() {
        let (base, srv) = spawn_test_server(6);
        let mut client = CurlClient::new().expect("libcurl available on macOS");

        // 1. Redirect 302 -> 200 resets headers
        let r = client
            .request("GET", &format!("{base}/redirect"), &[], None)
            .expect("redirect succeeds");
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"final");
        assert!(r.headers.iter().any(|(k, v)| k == "x-final" && v == "yes"));
        assert!(!r.headers.iter().any(|(k, _)| k == "x-old"));

        // 2. POST with non-empty body and custom headers
        let r = client
            .request(
                "POST",
                &format!("{base}/echo"),
                &["Content-Type: text/plain".into(), "X-Custom: 1".into()],
                Some(b"hello"),
            )
            .expect("post succeeds");
        assert_eq!(r.status, 201);
        assert_eq!(r.body, b"POST:hello");

        // 3. POST with empty body slice + explicit Expect header
        let r = client
            .request(
                "POST",
                &format!("{base}/echo"),
                &["Expect:".into()],
                Some(b""),
            )
            .expect("empty post succeeds");
        assert_eq!(r.status, 201);
        assert_eq!(r.body, b"POST:");

        // 4. PATCH with None body
        let r = client
            .request("PATCH", &format!("{base}/echo"), &[], None)
            .expect("patch none body succeeds");
        assert_eq!(r.status, 201);
        assert_eq!(r.body, b"PATCH:");

        // 5. 404 status
        let r = client
            .request("GET", &format!("{base}/missing"), &[], None)
            .expect("404 succeeds");
        assert_eq!(r.status, 404);
        assert_eq!(r.body, b"nope");

        srv.join().unwrap();

        // 6. Invalid URL / method (NUL byte) and transfer error (unsupported protocol)
        assert!(client.request("GET", "http://bad\0url", &[], None).is_err());
        assert!(client.request("GE\0T", &base, &[], None).is_err());
        assert!(client
            .request("GET", "noscheme://127.0.0.1:1/fail", &[], None)
            .is_err());

        // 7. Callback null / zero-size edge cases
        unsafe {
            assert_eq!(write_cb(ptr::null(), 1, 0, ptr::null_mut()), 0);
            assert_eq!(header_cb(ptr::null(), 1, 0, ptr::null_mut()), 0);
        }
    }

    #[test]
    fn url_origin_and_same_origin() {
        let o = |u: &str| url_origin(u);
        assert_eq!(
            o("https://A.Example/x"),
            Some(("https".into(), "a.example".into(), 443))
        );
        assert_eq!(
            o("HTTP://h:8080?q"),
            Some(("http".into(), "h".into(), 8080))
        );
        assert_eq!(o("http://h./#f"), Some(("http".into(), "h".into(), 80)));
        assert_eq!(
            o("http://[::1]:9/"),
            Some(("http".into(), "[::1]".into(), 9))
        );
        assert_eq!(
            o("https://[::1]"),
            Some(("https".into(), "[::1]".into(), 443))
        );
        for bad in [
            "http://[::1]x/",
            "http://[::1",
            "ftp://h/",
            "https://u:p@h/",
            "https://",
            "https:///x",
            "http://h:bad/",
            "http://:80/",
            "noscheme",
        ] {
            assert_eq!(o(bad), None, "{bad}");
        }
        assert!(same_origin("https://h/a", "https://H:443/b"));
        assert!(!same_origin("https://h/a", "http://h/a"));
        assert!(!same_origin("https://h/a", "https://h:8443/a"));
        assert!(!same_origin("https://h/a", "https://g/a"));
        assert!(!same_origin("ftp://h/a", "ftp://h/a"));
    }

    /// Serves `n` requests; records each request head.
    fn recording_server(
        n: usize,
        route: impl Fn(&str, &str) -> String + Send + 'static,
    ) -> (
        String,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        thread::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_bg = std::sync::Arc::clone(&seen);
        let h = thread::spawn(move || {
            for _ in 0..n {
                let Ok((mut s, _)) = listener.accept() else {
                    break;
                };
                let mut buf = [0u8; 8192];
                let k = s.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..k]).into_owned();
                let mut first = req.lines().next().unwrap_or("").split_whitespace();
                let (m, p) = (first.next().unwrap_or(""), first.next().unwrap_or("/"));
                let resp = route(m, p);
                seen_bg.lock().unwrap().push(req);
                let _ = s.write_all(resp.as_bytes());
            }
        });
        (base, seen, h)
    }

    fn redirect_to(status: &str, loc: &str) -> String {
        format!("HTTP/1.1 {status}\r\nLocation: {loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    }

    fn ok_body(m: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{m}",
            m.len()
        )
    }

    #[test]
    fn redirects_keep_credentials_on_their_origin() {
        let (other, other_seen, other_srv) = recording_server(1, |m, _| ok_body(m));
        let other_bg = other.clone();
        let (base, seen, srv) = recording_server(9, move |m, p| match p {
            "/cross" => redirect_to("302 Found", &format!("{other_bg}/land")),
            "/see-other" => redirect_to("303 See Other", "/final"),
            "/keep" => redirect_to("307 Temporary Redirect", "/final"),
            "/moved" => redirect_to("301 Moved Permanently", "/final"),
            "/write-cross" => redirect_to("307 Temporary Redirect", &format!("{other_bg}/w")),
            "/ftp" => redirect_to("302 Found", "ftp://127.0.0.1/x"),
            _ => ok_body(m),
        });
        let mut client = CurlClient::new().expect("libcurl");
        let creds: Vec<String> = vec![
            "Authorization: Bearer SECRET_A".into(),
            "PRIVATE-TOKEN: SECRET_B".into(),
            "X-Custom: SECRET_C".into(),
            "Accept: application/json".into(),
            "Content-Type: application/json".into(),
        ];

        // Another origin: followed as a GET without credentials.
        let r = client
            .request("GET", &format!("{base}/cross"), &creds, None)
            .unwrap();
        assert_eq!((r.status, r.body.as_slice()), (200, b"GET".as_slice()));
        other_srv.join().unwrap();
        let landed = other_seen.lock().unwrap().join("\n");
        assert!(!landed.contains("SECRET"), "{landed}");
        assert!(landed.contains("application/json"), "{landed}");

        // 303 turns a POST into a GET on the same origin, credentials kept.
        let r = client
            .request("POST", &format!("{base}/see-other"), &creds, Some(b"{}"))
            .unwrap();
        assert_eq!(r.body, b"GET");
        // 307 keeps the method and body.
        let r = client
            .request("PATCH", &format!("{base}/keep"), &creds, Some(b"{}"))
            .unwrap();
        assert_eq!(r.body, b"PATCH");
        // A renamed repository answers a write with 301 on the same origin:
        // the write goes to the new location, it is not turned into a read.
        let r = client
            .request("PUT", &format!("{base}/moved"), &creds, Some(b"{}"))
            .unwrap();
        assert_eq!(r.body, b"PUT");
        // A write is not sent to another origin.
        let e = client
            .request("POST", &format!("{base}/write-cross"), &creds, Some(b"{}"))
            .err()
            .unwrap();
        assert!(e.contains("another host"), "{e}");
        // Only http(s) locations.
        let e = client
            .request("GET", &format!("{base}/ftp"), &[], None)
            .err()
            .unwrap();
        assert!(e.contains("unsupported"), "{e}");
        srv.join().unwrap();
        let heads = seen.lock().unwrap().clone();
        assert!(heads[2].starts_with("GET /final") && heads[2].contains("SECRET_A"));
        assert!(!heads[2].to_ascii_lowercase().contains("content-type"));
        assert!(heads[4].starts_with("PATCH /final") && heads[4].contains("SECRET_B"));

        // A redirect loop stops.
        let (base, _seen, srv) =
            recording_server(MAX_REDIRECTS + 1, |_, _| redirect_to("302 Found", "/again"));
        let e = client
            .request("GET", &format!("{base}/again"), &[], None)
            .err()
            .unwrap();
        assert!(e.contains("too many redirects"), "{e}");
        srv.join().unwrap();
    }
}
