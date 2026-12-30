//! 指令群組的登記，以及請求在哪個行程執行。

use std::collections::HashMap;

use super::args::{self, Matches, Outcome};
use super::registry;
use super::spec::Command;
use crate::ipc::{self, Json};
use crate::shell::Var;

/// 解析時看得到的呼叫端狀態。
pub struct Ctx<'a> {
    pub cwd: &'a str,
    pub vars: &'a HashMap<String, Var>,
    pub temp: &'a [(String, String)],
}

impl Ctx<'_> {
    /// 呼叫端會傳給外部程式的變數。
    pub fn env(&self, key: &str) -> Option<String> {
        if let Some((_, v)) = self.temp.iter().rev().find(|(k, _)| k == key) {
            return Some(v.clone());
        }
        // The shell contains the caller's environment, including changes since startup.
        self.vars
            .get(key)
            .filter(|v| v.exported)
            .map(|v| v.val.clone())
    }
}

/// 一個原生指令要送出的內容。
pub struct Request {
    pub write: bool,
    pub fields: Vec<(String, Json)>,
    pub host_override: Option<String>,
}

impl Request {
    pub fn read(fields: Vec<(String, Json)>) -> Request {
        Request {
            write: false,
            fields,
            host_override: None,
        }
    }

    pub fn write(fields: Vec<(String, Json)>) -> Request {
        Request {
            write: true,
            ..Request::read(fields)
        }
    }

    pub fn on_host(mut self, host: Option<String>) -> Request {
        self.host_override = host;
        self
    }
}

/// 執行一種請求（`kind`）。`None`：不是這個群組的。
#[cfg(target_os = "macos")]
pub type Handler =
    fn(&str, &Json, &str, Option<&str>, &mut crate::curl_ffi::CurlClient) -> Option<Json>;

/// 一個指令群組：一個檔案的指令表與處理。
pub struct Group {
    pub commands: &'static [Command],
    /// `None`：這個形式交給原版。
    pub build: fn(&Command, &Matches, &Ctx) -> Option<Request>,
    #[cfg(target_os = "macos")]
    pub read: Handler,
    #[cfg(target_os = "macos")]
    pub write: Handler,
}

impl Group {
    /// 還沒有原生指令的群組。
    pub const EMPTY: Group = Group {
        commands: &[],
        build: |_, _, _| None,
        #[cfg(target_os = "macos")]
        read: |_, _, _, _, _| None,
        #[cfg(target_os = "macos")]
        write: |_, _, _, _, _| None,
    };
}

/// 各群組的指令表。
pub fn tables(groups: &[&Group]) -> Vec<&'static [Command]> {
    groups.iter().map(|group| group.commands).collect()
}

/// `args`（不含程式名）要送出什麼。指令表以外的形式回 `None`。
pub fn build(groups: &[&Group], args: &[String], ctx: &Ctx) -> Option<Request> {
    let (group, command, used) = groups.iter().find_map(|group| {
        registry::find(&[group.commands], args).map(|(c, used)| (*group, c, used))
    })?;
    match args::parse(command, &args[used..]) {
        Outcome::Run(matches) => (group.build)(command, &matches, ctx),
        Outcome::Help | Outcome::Error(_) => None,
    }
}

pub struct ExecResult {
    pub status: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// 由本行程送出請求，不是 daemon。
    pub local: bool,
}

fn result(reply: &Json) -> ExecResult {
    let bytes = |key: &str| reply.get_str(key).unwrap_or("").as_bytes().to_vec();
    ExecResult {
        status: reply.get_i64("exit_code").unwrap_or(1) as i32,
        stdout: bytes("stdout"),
        stderr: bytes("stderr"),
        local: false,
    }
}

/// 在 daemon 執行請求。沒有原版時，只有確定 daemon 未開始讀取，才由 `local`
/// 在本行程執行。已送出而沒有收到回覆的寫入不重送。
pub fn send(
    req: &Json,
    write: bool,
    has_original: bool,
    local: impl FnOnce(&Json) -> Option<Json>,
) -> Option<ExecResult> {
    // A unit test never reaches a daemon or a server, so nothing leaves the machine.
    if cfg!(test) {
        return None;
    }
    let dir = ipc::daemon_dir(None);
    let timeout = ipc::forge_timeout_ms();
    let reply = if !write && !has_original {
        ipc::rpc_read_without_original(&dir, req, timeout)
    } else {
        ipc::rpc_once(&dir, req, timeout)
    };
    match reply {
        Some(Ok(reply)) => {
            if !write
                && (reply.get_i64("exit_code").is_none()
                    || reply.get_str("stdout").is_none()
                    || reply.get_str("stderr").is_none())
            {
                return None;
            }
            return Some(result(&reply));
        }
        Some(Err(e)) if write => {
            let stderr = format!(
                "rush: no complete reply from rush --daemon ({e})\n{}",
                ipc::WRITE_MAY_HAVE_HAPPENED
            );
            return Some(ExecResult {
                status: 1,
                stdout: Vec::new(),
                stderr: stderr.into_bytes(),
                local: false,
            });
        }
        // An uncertain native read cannot start again in the client.
        Some(Err(_)) if !has_original => return None,
        Some(Err(_)) | None => {}
    }
    if has_original {
        return None;
    }
    let reply = local(req)?;
    (reply.get_bool("fallback") != Some(true)).then(|| ExecResult {
        local: true,
        ..result(&reply)
    })
}

/// Give the client evidence for a fallback from either forge's read handler.
#[cfg(target_os = "macos")]
pub(crate) fn mark_read_fallback(mut reply: Json, started: bool) -> Json {
    if reply.get_bool("fallback") != Some(true) {
        return reply;
    }
    if let Json::Object(fields) = &mut reply {
        fields.push(("read_started".into(), Json::Bool(started)));
    }
    reply
}
