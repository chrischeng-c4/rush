//! `gh`／`glab` 測試共用的假 HTTP 伺服器：只聽 localhost（或一個 Unix socket），
//! 記錄每個請求，回放呼叫端決定的回應。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct RecordedReq {
    pub method: String,
    pub path: String,
    /// 名稱是小寫。
    pub headers: HashMap<String, String>,
    pub body: String,
}

impl RecordedReq {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(|s| s.as_str())
    }
}

pub struct Reply {
    /// 例如 `200 OK`。
    pub status: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// Malformed UTF-8 fixtures need exact response bytes.
    pub raw_body: Option<Vec<u8>>,
    /// 收到請求後不回應就關閉連線。
    pub hang_up: bool,
}

impl Reply {
    pub fn new(status: &str, body: impl Into<String>) -> Reply {
        Reply {
            status: status.to_string(),
            headers: Vec::new(),
            body: body.into(),
            raw_body: None,
            hang_up: false,
        }
    }

    pub fn bytes(status: &str, body: Vec<u8>) -> Reply {
        Reply {
            raw_body: Some(body),
            ..Self::new(status, "")
        }
    }
}

type Handler = dyn Fn(&RecordedReq) -> Reply + Send + Sync;

pub struct MockServer {
    /// `http://127.0.0.1:<port>`；Unix socket 的伺服器是空字串。
    pub base_url: String,
    recorded: Arc<Mutex<Vec<RecordedReq>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

fn read_request(stream: &mut impl Read) -> Option<RecordedReq> {
    let mut raw = Vec::with_capacity(4096);
    let mut buf = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut buf).ok()?;
        if n == 0 {
            return None;
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
        if raw.len() > 1024 * 1024 {
            return None;
        }
    }

    let head = String::from_utf8_lossy(&raw[..header_end - 4]).into_owned();
    let mut lines = head.split("\r\n");
    let mut parts = lines.next()?.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let length: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut body = raw[header_end..].to_vec();
    while body.len() < length {
        let n = stream.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&buf[..n]);
    }
    body.truncate(length);

    Some(RecordedReq {
        method,
        path,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn answer(stream: &mut (impl Read + Write), handler: &Handler, seen: &Mutex<Vec<RecordedReq>>) {
    let Some(req) = read_request(stream) else {
        return;
    };
    let reply = handler(&req);
    seen.lock().unwrap().push(req);
    if reply.hang_up {
        return;
    }
    let extra: String = reply
        .headers
        .iter()
        .map(|(k, v)| format!("{k}: {v}\r\n"))
        .collect();
    let kind = if reply
        .headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    {
        ""
    } else {
        "Content-Type: application/json\r\n"
    };
    let body = reply.raw_body.as_deref().unwrap_or(reply.body.as_bytes());
    let head = format!(
        "HTTP/1.1 {}\r\n{kind}{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
        reply.status,
        body.len(),
    );
    if stream.write_all(head.as_bytes()).is_ok() {
        let _ = stream.write_all(body);
    }
}

impl MockServer {
    /// `None`：這個環境不能用 loopback TCP（例如沙箱）。
    pub fn start(
        handler: impl Fn(&RecordedReq) -> Reply + Send + Sync + 'static,
    ) -> Option<MockServer> {
        let listener = TcpListener::bind("127.0.0.1:0").ok()?;
        let addr = listener.local_addr().ok()?;
        TcpStream::connect(addr).ok()?;
        listener.set_nonblocking(true).ok()?;
        while let Ok((probe, _)) = listener.accept() {
            drop(probe);
        }
        Some(Self::serve(
            format!("http://{addr}"),
            Arc::new(handler),
            move || {
                let (s, _) = listener.accept()?;
                s.set_nonblocking(false)?;
                s.set_read_timeout(Some(Duration::from_secs(2)))?;
                Ok(s)
            },
        ))
    }

    pub fn start_unix(
        path: &Path,
        handler: impl Fn(&RecordedReq) -> Reply + Send + Sync + 'static,
    ) -> Option<MockServer> {
        let listener = UnixListener::bind(path).ok()?;
        listener.set_nonblocking(true).ok()?;
        Some(Self::serve(String::new(), Arc::new(handler), move || {
            let (s, _) = listener.accept()?;
            s.set_nonblocking(false)?;
            s.set_read_timeout(Some(Duration::from_secs(2)))?;
            Ok(s)
        }))
    }

    fn serve<S: Read + Write>(
        base_url: String,
        handler: Arc<Handler>,
        accept: impl Fn() -> std::io::Result<S> + Send + 'static,
    ) -> MockServer {
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, stopped) = (Arc::clone(&recorded), Arc::clone(&stop));
        let handle = thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                match accept() {
                    Ok(mut stream) => answer(&mut stream, handler.as_ref(), &seen),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        MockServer {
            base_url,
            recorded,
            stop,
            handle: Some(handle),
        }
    }

    pub fn take_recorded(&self) -> Vec<RecordedReq> {
        std::mem::take(&mut *self.recorded.lock().unwrap())
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
