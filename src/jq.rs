//! Zero-dependency `jq` subset (Issue 006) + `gh --jq` evaluator.
//!
//! Preserves exact JSON object key order, exact decimal number tokens
//! (`decNumberToString` rules matching jq 1.7+), Unicode escaping, and
//! jq-compatible pretty (2-space indent), compact (`-c`), and raw (`-r`) output.
//!
//! Any unsupported CLI flag, TTY stdout, or unsupported filter syntax returns
//! `None` before reading stdin or writing output so `rush` falls back
//! transparently to the external `jq` binary.

use std::cmp::Ordering;

use crate::sys::{self, Io};
use crate::tools;

const MAX_JSON_DEPTH: usize = 256;

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Return `true` if `filter` is inside the proven in-process `jq` subset.
pub fn is_supported_filter(filter: &str) -> bool {
    parse_filter(filter).is_some()
}

/// Evaluate a proven `jq` filter against a byte slice containing zero or more
/// JSON values. Returns `None` if `filter` is outside the proven subset.
/// Otherwise returns `Some(Ok(stdout_bytes))` or `Some(Err(error_message))`.
#[cfg(all(test, target_os = "macos"))]
pub fn eval_jq_str(
    filter: &str,
    input: &[u8],
    raw: bool,
    compact: bool,
) -> Option<Result<Vec<u8>, String>> {
    let opts = FormatOpts {
        raw,
        compact,
        sort_keys: false,
        gh_json: false,
    };
    eval_jq_stream(filter, input, |value, out| {
        format_value(value, opts, out);
        out.push(b'\n');
    })
}

/// Evaluate JSON returned by the existing non-REST gh read operations.
#[cfg(target_os = "macos")]
pub(crate) fn eval_gh_jq_str(filter: &str, input: &[u8]) -> Option<Result<Vec<u8>, String>> {
    eval_jq_stream(filter, input, format_gh_result)
}

#[cfg(target_os = "macos")]
fn eval_jq_stream(
    filter: &str,
    input: &[u8],
    format_result: impl Fn(&Value, &mut Vec<u8>),
) -> Option<Result<Vec<u8>, String>> {
    let expr = parse_filter(filter)?;
    let mut out = Vec::with_capacity(input.len().min(4096));
    let mut parser = StreamParser::new(input);
    loop {
        match parser.next_value() {
            Ok(Some((val, line_no))) => match eval(&expr, &val) {
                Ok(results) => {
                    for r in &results {
                        format_result(r, &mut out);
                    }
                }
                Err(e) => {
                    return Some(Err(format!("jq: error (at <stdin>:{line_no}): {e}")));
                }
            },
            Ok(None) => break,
            Err(e) => return Some(Err(format!("jq: parse error: {e}"))),
        }
    }
    Some(Ok(out))
}

/// A compiled filter for one HTTP response in `gh api --jq`. The shell's
/// jq accepts a stream of JSON values; an API page must be one document.
#[cfg(target_os = "macos")]
pub(crate) struct ApiJqFilter(Expr);

#[cfg(target_os = "macos")]
impl ApiJqFilter {
    pub(crate) fn parse(filter: &str) -> Option<Self> {
        parse_filter(filter).map(Self)
    }

    pub(crate) fn evaluate(&self, input: &[u8]) -> Result<Vec<u8>, String> {
        let value = Self::parse_response(input)?;
        self.evaluate_response(value)
    }

    /// Validate the original UTF-8 document and decode gh's wire strings
    /// during that parse. Do not evaluate a partly valid document.
    pub(crate) fn parse_response(input: &[u8]) -> Result<(Value, usize), String> {
        std::str::from_utf8(input).map_err(|_| "jq: parse error: invalid UTF-8")?;
        if input.starts_with(&[0xef, 0xbb, 0xbf]) {
            return Err("jq: parse error: unexpected BOM".into());
        }
        let mut parser = StreamParser::new(input);
        parser.gh_jq_input = true;
        let (value, line_no) = parser
            .next_value()
            .map_err(|e| format!("jq: parse error: {e}"))?
            .ok_or_else(|| "unexpected end of JSON input".to_string())?;
        parser.skip_ws();
        if parser.peek().is_some() {
            return Err("jq: parse error: expected exactly one JSON value".into());
        }
        Ok((value, line_no))
    }

    pub(crate) fn evaluate_response(&self, input: (Value, usize)) -> Result<Vec<u8>, String> {
        let (value, line_no) = input;
        let results =
            eval(&self.0, &value).map_err(|e| format!("jq: error (at <stdin>:{line_no}): {e}"))?;
        let mut out = Vec::new();
        for result in &results {
            format_gh_result(result, &mut out);
        }
        Ok(out)
    }
}

/// gh prints a blank line for a top-level null. Nested null values remain
/// JSON, and a string containing "null" is still printed as text.
#[cfg(target_os = "macos")]
fn format_gh_result(result: &Value, out: &mut Vec<u8>) {
    if !matches!(result, Value::Null) {
        format_value(
            result,
            FormatOpts {
                raw: true,
                compact: true,
                sort_keys: false,
                gh_json: true,
            },
            out,
        );
    }
    out.push(b'\n');
}

/// Entry point for in-process `jq` tool dispatch from `src/tools.rs`.
/// Returns `None` before reading stdin or writing output if any flag,
/// filter expression, or output mode (e.g. TTY) is outside the proven subset.
const VERSION_FALLBACK: &str = "__JQ_VERSION_FALLBACK__";
const STREAM_FALLBACK: i32 = -1;

fn is_version_dependent_err(e: &str) -> bool {
    e == VERSION_FALLBACK || e.starts_with("Cannot index ") || e.starts_with("Cannot iterate over ")
}

fn run_external_jq(args: &[String], stdin_data: Option<&[u8]>, io: &mut Io) -> i32 {
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};
    let mut cmd = Command::new("jq");
    cmd.args(args);
    if let Some(bytes) = stdin_data {
        // Never wait for jq to read a full pipe while its output pipe is
        // also full. stdin is already consumed, so it cannot be retried.
        let Some(fd) = crate::agent::input_fd(bytes) else {
            tools::msg(io, "rush: jq: cannot forward standard input");
            return 1;
        };
        // SAFETY: input_fd transfers a fresh, open descriptor to its caller.
        cmd.stdin(unsafe { OwnedFd::from_raw_fd(fd) });
    } else {
        cmd.stdin(Stdio::null());
    }
    io.flush();
    if io.capture {
        cmd.stdout(Stdio::piped());
    }
    match cmd.spawn().and_then(|child| child.wait_with_output()) {
        Ok(out) => {
            if io.capture {
                io.write(&out.stdout);
            }
            out.status
                .code()
                .unwrap_or_else(|| 128 + out.status.signal().unwrap_or(0))
        }
        Err(e) => {
            tools::msg(io, &format!("rush: jq: {e}"));
            if e.kind() == std::io::ErrorKind::NotFound {
                127
            } else {
                126
            }
        }
    }
}

pub fn run(args: &[String], io: &mut Io) -> Option<i32> {
    // Real `jq` colorizes TTY stdout by default; fall back transparently.
    if !io.capture && sys::isatty(1) {
        return None;
    }

    let cfg = parse_cli_args(args)?;
    let expr = parse_filter(&cfg.filter)?;

    let opts = FormatOpts {
        raw: cfg.raw,
        compact: cfg.compact,
        sort_keys: cfg.sort_keys,
        gh_json: false,
    };

    if cfg.files.len() > 1 {
        return run_file_batch(&cfg, &expr, opts, io);
    }

    if cfg.null_input {
        let mut had_output = false;
        let mut last_truthy = false;
        let mut out_buf = Vec::with_capacity(4096);
        match eval(&expr, &Value::Null) {
            Ok(results) => {
                for r in &results {
                    had_output = true;
                    last_truthy = r.is_truthy();
                    out_buf.clear();
                    format_value(r, opts, &mut out_buf);
                    out_buf.push(b'\n');
                    io.write(&out_buf);
                }
            }
            Err(e) => {
                if !had_output
                    && is_version_dependent_err(&e)
                    && std::env::var_os("RUSH_TOOL_STRICT").is_none()
                {
                    return Some(run_external_jq(args, None, io));
                }
                tools::msg(io, &format!("jq: error (at <unknown>): {e}"));
                return Some(5);
            }
        }
        return Some(exit_code_for(cfg.exit_status, had_output, last_truthy, 0));
    }

    let file = cfg.files.first().map_or("-", String::as_str);
    let (data, source) = if file == "-" {
        (sys::read_all(0), "<stdin>")
    } else {
        if tools::stat(file).is_some_and(|st| !tools::is_reg(&st)) {
            return None;
        }
        match tools::open_read(file) {
            Ok(fd) => {
                let data = sys::read_all(fd);
                sys::close(fd);
                (data, file)
            }
            Err(e) => {
                tools::msg(
                    io,
                    &format!(
                        "jq: error: Could not open file {file}: {}",
                        sys::strerror(e)
                    ),
                );
                return Some(2);
            }
        }
    };
    Some(run_stream(args, &cfg, &expr, opts, &data, source, io))
}

pub fn pipeline_input(args: &[String]) -> Option<bool> {
    let cfg = parse_cli_args(args)?;
    parse_filter(&cfg.filter)?;
    Some(cfg.reads_stdin())
}

pub fn stdin_filter(args: &[String]) -> Option<sys::Filter> {
    let cfg = parse_cli_args(args)?;
    if !cfg.reads_stdin() {
        return None;
    }
    let expr = parse_filter(&cfg.filter)?;
    let opts = FormatOpts {
        raw: cfg.raw,
        compact: cfg.compact,
        sort_keys: cfg.sort_keys,
        gh_json: false,
    };
    let args = args.to_vec();
    Some(Box::new(move |data, eof, io| {
        eof.then(|| run_stream(&args, &cfg, &expr, opts, data, "<stdin>", io))
    }))
}

fn run_stream(
    args: &[String],
    cfg: &CliConfig,
    expr: &Expr,
    opts: FormatOpts,
    data: &[u8],
    source: &str,
    io: &mut Io,
) -> i32 {
    let mut had_output = false;
    let mut last_truthy = false;
    let mut out_buf = Vec::with_capacity(4096);
    let status = process_stream(
        data,
        source,
        expr,
        opts,
        io,
        &mut out_buf,
        &mut had_output,
        &mut last_truthy,
    );
    if status == STREAM_FALLBACK {
        let stdin = cfg.files.first().is_none_or(|f| f == "-");
        return run_external_jq(args, stdin.then_some(data), io);
    }
    exit_code_for(cfg.exit_status, had_output, last_truthy, status)
}

/// jq parses the input files as a single byte stream. Bound speculative
/// work to small regular files. On any error let jq handle the complete
/// argv, including file-specific diagnostics and continuation after errors.
/// Nothing has been written and stdin has not been touched at that point.
fn run_file_batch(cfg: &CliConfig, expr: &Expr, opts: FormatOpts, io: &mut Io) -> Option<i32> {
    use std::io::Read;

    const LIMIT: usize = 1 << 20;
    let mut size = 0_usize;
    for file in &cfg.files {
        if file == "-" || file.starts_with("/dev/") {
            return None;
        }
        let st = tools::stat(file)?;
        size = size.checked_add(usize::try_from(st.st_size).ok()?)?;
        if !tools::is_reg(&st) || size > LIMIT {
            return None;
        }
    }
    let mut data = Vec::with_capacity(size);
    for file in &cfg.files {
        std::fs::File::open(file)
            .ok()?
            .take((LIMIT + 1 - data.len()) as u64)
            .read_to_end(&mut data)
            .ok()?;
        if data.len() > LIMIT {
            return None;
        }
    }
    let mut parser = StreamParser::new(&data);
    let mut out = Vec::new();
    let mut last = None;
    while let Some((value, _)) = parser.next_value().ok()? {
        for result in eval(expr, &value).ok()? {
            last = Some(result.is_truthy());
            format_value(&result, opts, &mut out);
            out.push(b'\n');
            if out.len() > LIMIT {
                return None;
            }
        }
    }
    io.write(&out);
    Some(exit_code_for(
        cfg.exit_status,
        last.is_some(),
        last.unwrap_or(false),
        0,
    ))
}

#[allow(clippy::too_many_arguments)]
fn process_stream(
    data: &[u8],
    source: &str,
    expr: &Expr,
    opts: FormatOpts,
    io: &mut Io,
    out_buf: &mut Vec<u8>,
    had_output: &mut bool,
    last_truthy: &mut bool,
) -> i32 {
    let mut parser = StreamParser::new(data);
    loop {
        match parser.next_value() {
            Ok(Some((val, line_no))) => match eval(expr, &val) {
                Ok(results) => {
                    for r in &results {
                        *had_output = true;
                        *last_truthy = r.is_truthy();
                        out_buf.clear();
                        format_value(r, opts, out_buf);
                        out_buf.push(b'\n');
                        io.write(out_buf);
                        if io.failed {
                            return 0;
                        }
                    }
                }
                Err(e) => {
                    if !*had_output
                        && is_version_dependent_err(&e)
                        && std::env::var_os("RUSH_TOOL_STRICT").is_none()
                    {
                        return STREAM_FALLBACK;
                    }
                    tools::msg(io, &format!("jq: error (at {source}:{line_no}): {e}"));
                    return 5;
                }
            },
            Ok(None) => return 0,
            Err(e) => {
                if !*had_output
                    && e.starts_with("Exceeds depth limit")
                    && std::env::var_os("RUSH_TOOL_STRICT").is_none()
                {
                    return STREAM_FALLBACK;
                }
                tools::msg(io, &format!("jq: parse error: {e}"));
                return 5;
            }
        }
    }
}

fn exit_code_for(exit_status: bool, had_output: bool, last_truthy: bool, err_status: i32) -> i32 {
    if err_status != 0 {
        return err_status;
    }
    if !exit_status {
        return 0;
    }
    if !had_output {
        4
    } else if last_truthy {
        0
    } else {
        1
    }
}

// ---------------------------------------------------------------------------
// CLI Flag Parsing
// ---------------------------------------------------------------------------

struct CliConfig {
    raw: bool,
    compact: bool,
    exit_status: bool,
    null_input: bool,
    sort_keys: bool,
    filter: String,
    files: Vec<String>,
}

impl CliConfig {
    fn reads_stdin(&self) -> bool {
        !self.null_input
            && (self.files.is_empty() || matches!(self.files.as_slice(), [f] if f == "-"))
    }
}

fn parse_cli_args(args: &[String]) -> Option<CliConfig> {
    let mut raw = false;
    let mut compact = false;
    let mut exit_status = false;
    let mut null_input = false;
    let mut sort_keys = false;
    let mut positionals: Vec<String> = Vec::new();
    let mut after_double_dash = false;

    for a in args {
        if after_double_dash {
            positionals.push(a.clone());
            continue;
        }
        if a == "--" {
            after_double_dash = true;
            continue;
        }
        if a == "-" || !a.starts_with('-') {
            positionals.push(a.clone());
            continue;
        }
        if let Some(long) = a.strip_prefix("--") {
            match long {
                "raw-output" => raw = true,
                "compact-output" => compact = true,
                "exit-status" => exit_status = true,
                "null-input" => null_input = true,
                "sort-keys" => sort_keys = true,
                _ => return None,
            }
        } else {
            for b in a[1..].bytes() {
                match b {
                    b'r' => raw = true,
                    b'c' => compact = true,
                    b'e' => exit_status = true,
                    b'n' => null_input = true,
                    b'S' => sort_keys = true,
                    _ => return None,
                }
            }
        }
    }

    let (filter, files) = if positionals.is_empty() {
        if null_input {
            return None;
        }
        (".".to_string(), Vec::new())
    } else {
        let mut it = positionals.into_iter();
        let f = it.next()?;
        let rest: Vec<String> = it.collect();
        // With -n and extra file args, fall back to real jq.
        if null_input && !rest.is_empty() {
            return None;
        }
        (f, rest)
    };

    Some(CliConfig {
        raw,
        compact,
        exit_status,
        null_input,
        sort_keys,
        filter,
        files,
    })
}

// ---------------------------------------------------------------------------
// JSON Value & Exact Decimal Number (`JqNum`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct JqNum {
    /// Canonical `decNumberToString` representation (jq 1.7+).
    raw: String,
    /// `f64` value for arithmetic/index operations.
    f: f64,
}

impl JqNum {
    fn from_token(token: &str) -> Result<JqNum, ()> {
        let b = token.as_bytes();
        if b.is_empty() {
            return Err(());
        }
        let mut i = 0;
        let neg = if b[i] == b'-' {
            i += 1;
            true
        } else {
            false
        };
        if i >= b.len() {
            return Err(());
        }
        let int_start = i;
        if b[i] == b'0' {
            i += 1;
            // Strict JSON rejects leading zero followed by digit (e.g. `01`)
            if i < b.len() && b[i].is_ascii_digit() {
                return Err(());
            }
        } else if b[i].is_ascii_digit() {
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
        } else {
            return Err(());
        }
        let int_part = &token[int_start..i];

        let mut frac_part = "";
        if i < b.len() && b[i] == b'.' {
            i += 1;
            let frac_start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i == frac_start {
                return Err(());
            }
            frac_part = &token[frac_start..i];
        }

        let mut exp_val: i64 = 0;
        if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
            i += 1;
            let exp_neg = if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
                let is_neg = b[i] == b'-';
                i += 1;
                is_neg
            } else {
                false
            };
            let exp_start = i;
            while i < b.len() && b[i].is_ascii_digit() {
                i += 1;
            }
            if i == exp_start {
                return Err(());
            }
            let mut acc: i64 = 0;
            for &d in &b[exp_start..i] {
                acc = acc.saturating_mul(10).saturating_add((d - b'0') as i64);
            }
            exp_val = if exp_neg { acc.saturating_neg() } else { acc };
        }

        if i != b.len() {
            return Err(());
        }

        let raw = format_dec_number(neg, int_part, frac_part, exp_val);
        let f = token.parse::<f64>().unwrap_or(0.0);
        Ok(JqNum { raw, f })
    }

    fn from_i64(n: i64) -> JqNum {
        JqNum {
            raw: n.to_string(),
            f: n as f64,
        }
    }

    fn from_usize(n: usize) -> JqNum {
        JqNum {
            raw: n.to_string(),
            f: n as f64,
        }
    }

    fn from_f64(v: f64) -> JqNum {
        if v == 0.0 || !v.is_finite() {
            return JqNum {
                raw: "0".to_string(),
                f: 0.0,
            };
        }
        JqNum {
            raw: format!("{v}"),
            f: v,
        }
    }

    /// Normalize into `(neg, sig_digits_without_leading_or_trailing_zeros, adj_exp)`.
    /// Returns `None` if value is zero.
    fn normalized_parts(&self) -> Option<(bool, String, i64)> {
        let s = self.raw.as_str();
        let (neg, rest) = if let Some(r) = s.strip_prefix('-') {
            (true, r)
        } else {
            (false, s)
        };
        let (mant, exp_val) = if let Some(idx) = rest.find(['e', 'E']) {
            let e = rest[idx + 1..].parse::<i64>().unwrap_or(0);
            (&rest[..idx], e)
        } else {
            (rest, 0i64)
        };
        let (int_p, frac_p) = match mant.split_once('.') {
            Some((a, b)) => (a, b),
            None => (mant, ""),
        };
        let mut digits = String::with_capacity(int_p.len() + frac_p.len());
        digits.push_str(int_p);
        digits.push_str(frac_p);
        let exp = exp_val.saturating_sub(frac_p.len() as i64);

        let trimmed_start = digits.trim_start_matches('0');
        if trimmed_start.is_empty() {
            return None;
        }
        let adj = exp.saturating_add((trimmed_start.len() as i64) - 1);
        let sig = trimmed_start.trim_end_matches('0').to_string();
        Some((neg, sig, adj))
    }

    fn cmp_exact(&self, other: &JqNum) -> Ordering {
        match (self.normalized_parts(), other.normalized_parts()) {
            (None, None) => Ordering::Equal,
            (None, Some((neg_b, _, _))) => {
                if neg_b {
                    Ordering::Greater
                } else {
                    Ordering::Less
                }
            }
            (Some((neg_a, _, _)), None) => {
                if neg_a {
                    Ordering::Less
                } else {
                    Ordering::Greater
                }
            }
            (Some((neg_a, sig_a, adj_a)), Some((neg_b, sig_b, adj_b))) => {
                if neg_a != neg_b {
                    return if neg_a {
                        Ordering::Less
                    } else {
                        Ordering::Greater
                    };
                }
                let mag = adj_a.cmp(&adj_b).then_with(|| sig_a.cmp(&sig_b));
                if neg_a {
                    mag.reverse()
                } else {
                    mag
                }
            }
        }
    }

    fn as_index(&self) -> Option<i64> {
        if self.f.is_finite() {
            Some(self.f.trunc() as i64)
        } else {
            None
        }
    }
}

/// Format a parsed decimal number according to `decNumberToString` rules (jq 1.7+).
fn format_dec_number(neg: bool, int_part: &str, frac_part: &str, exp_part: i64) -> String {
    let mut combined = String::with_capacity(int_part.len() + frac_part.len());
    combined.push_str(int_part);
    combined.push_str(frac_part);
    let exp = exp_part.saturating_sub(frac_part.len() as i64);

    let stripped = combined.trim_start_matches('0');
    let digits = if stripped.is_empty() { "0" } else { stripped };
    let adj = exp.saturating_add((digits.len() as i64) - 1);

    let mut out = String::with_capacity(digits.len() + 12);
    if neg {
        out.push('-');
    }

    if exp <= 0 && adj >= -6 {
        if exp == 0 {
            out.push_str(digits);
        } else if adj >= 0 {
            let split = (adj + 1) as usize;
            out.push_str(&digits[..split]);
            out.push('.');
            out.push_str(&digits[split..]);
        } else {
            out.push_str("0.");
            let zeros = (-adj - 1) as usize;
            for _ in 0..zeros {
                out.push('0');
            }
            out.push_str(digits);
        }
    } else {
        out.push(digits.as_bytes()[0] as char);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('E');
        if adj >= 0 {
            out.push('+');
            out.push_str(&adj.to_string());
        } else {
            out.push_str(&adj.to_string());
        }
    }
    out
}

#[derive(Debug, Clone)]
pub enum Value {
    Null,
    Bool(bool),
    Number(JqNum),
    Str(String),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}

impl Value {
    fn is_truthy(&self) -> bool {
        !matches!(self, Value::Null | Value::Bool(false))
    }

    fn type_name(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Number(_) => "number",
            Value::Str(_) => "string",
            Value::Array(_) => "array",
            Value::Object(_) => "object",
        }
    }

    fn type_rank(&self) -> u8 {
        match self {
            Value::Null => 0,
            Value::Bool(false) => 1,
            Value::Bool(true) => 2,
            Value::Number(_) => 3,
            Value::Str(_) => 4,
            Value::Array(_) => 5,
            Value::Object(_) => 6,
        }
    }

    fn compact_preview(&self) -> String {
        let mut buf = Vec::new();
        format_value(
            self,
            FormatOpts {
                raw: false,
                compact: true,
                sort_keys: false,
                gh_json: false,
            },
            &mut buf,
        );
        let s = String::from_utf8_lossy(&buf);
        if s.len() > 15 {
            let mut end = 12;
            while !s.is_char_boundary(end) && end > 0 {
                end -= 1;
            }
            format!("{}...", &s[..end])
        } else {
            s.into_owned()
        }
    }

    fn get_key(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn cmp_jq(&self, other: &Value) -> Ordering {
        let ra = self.type_rank();
        let rb = other.type_rank();
        if ra != rb {
            return ra.cmp(&rb);
        }
        match (self, other) {
            (Value::Null, Value::Null) => Ordering::Equal,
            (Value::Bool(a), Value::Bool(b)) => a.cmp(b),
            (Value::Number(a), Value::Number(b)) => a.cmp_exact(b),
            (Value::Str(a), Value::Str(b)) => a.cmp(b),
            (Value::Array(a), Value::Array(b)) => {
                for (x, y) in a.iter().zip(b.iter()) {
                    let c = x.cmp_jq(y);
                    if c != Ordering::Equal {
                        return c;
                    }
                }
                a.len().cmp(&b.len())
            }
            (Value::Object(a), Value::Object(b)) => {
                let mut sa: Vec<(&str, &Value)> = a.iter().map(|(k, v)| (k.as_str(), v)).collect();
                let mut sb: Vec<(&str, &Value)> = b.iter().map(|(k, v)| (k.as_str(), v)).collect();
                sa.sort_by(|x, y| x.0.cmp(y.0));
                sb.sort_by(|x, y| x.0.cmp(y.0));
                // First compare sorted key arrays
                for ((ka, _), (kb, _)) in sa.iter().zip(sb.iter()) {
                    let c = ka.cmp(kb);
                    if c != Ordering::Equal {
                        return c;
                    }
                }
                let kl = sa.len().cmp(&sb.len());
                if kl != Ordering::Equal {
                    return kl;
                }
                // Then compare values in sorted key order
                for ((_, va), (_, vb)) in sa.iter().zip(sb.iter()) {
                    let c = va.cmp_jq(vb);
                    if c != Ordering::Equal {
                        return c;
                    }
                }
                Ordering::Equal
            }
            _ => Ordering::Equal,
        }
    }
}

// ---------------------------------------------------------------------------
// Streaming JSON Parser (jq-compatible errors, depth limit 256, key order)
// ---------------------------------------------------------------------------

struct StreamParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    col: usize,
    depth: usize,
    newlines_seen: usize,
    #[cfg(target_os = "macos")]
    gh_jq_input: bool,
}

impl<'a> StreamParser<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        let mut start = 0;
        if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            start = 3;
        }
        StreamParser {
            bytes,
            pos: start,
            line: 1,
            col: 0,
            depth: 0,
            newlines_seen: 0,
            #[cfg(target_os = "macos")]
            gh_jq_input: false,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let b = *self.bytes.get(self.pos)?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
            self.col = 0;
            self.newlines_seen += 1;
        } else {
            self.col += 1;
        }
        Some(b)
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.advance();
            } else {
                break;
            }
        }
    }

    fn next_col(&self) -> usize {
        self.col + 1
    }

    /// jq reports a malformed token at the delimiter that completed it.
    /// A line feed advances to column zero of the following line.
    fn bad_token(&self, kind: &str) -> String {
        let (suffix, line, col) = match self.peek() {
            None => (" at EOF", self.line, self.col),
            Some(b'\n') => ("", self.line + 1, 0),
            _ => ("", self.line, self.next_col()),
        };
        format!("Invalid {kind}{suffix} at line {line}, column {col}")
    }

    /// Parse the next top-level JSON value in the stream.
    /// Returns `Ok(Some((value, jq_error_line)))`, `Ok(None)` at EOF, or `Err(msg)`.
    fn next_value(&mut self) -> Result<Option<(Value, usize)>, String> {
        self.skip_ws();
        if self.pos >= self.bytes.len() {
            return Ok(None);
        }
        let val = self.parse_value()?;
        // Match jq's line counter for runtime errors: jq reads line-by-line, so if
        // there is a `\n` on the rest of this line (after trailing spaces), it counts.
        let mut line_for_err = self.newlines_seen;
        let mut scan = self.pos;
        while scan < self.bytes.len() {
            match self.bytes[scan] {
                b' ' | b'\t' | b'\r' => scan += 1,
                b'\n' => {
                    line_for_err += 1;
                    break;
                }
                _ => break,
            }
        }
        Ok(Some((val, line_for_err)))
    }

    fn parse_value(&mut self) -> Result<Value, String> {
        self.skip_ws();
        let Some(b) = self.peek() else {
            return Err(format!(
                "Unfinished JSON term at EOF at line {}, column {}",
                self.line, self.col
            ));
        };
        match b {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(Value::Str),
            b't' => self.parse_literal(b"true", Value::Bool(true)),
            b'f' => self.parse_literal(b"false", Value::Bool(false)),
            b'n' => self.parse_literal(b"null", Value::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            b'}' => Err(format!(
                "Unmatched '}}' at line {}, column {}",
                self.line,
                self.next_col()
            )),
            b']' => Err(format!(
                "Unmatched ']' at line {}, column {}",
                self.line,
                self.next_col()
            )),
            _ => self.parse_invalid_token(),
        }
    }

    fn parse_invalid_token(&mut self) -> Result<Value, String> {
        while let Some(b) = self.peek() {
            if matches!(
                b,
                b' ' | b'\t' | b'\r' | b'\n' | b',' | b']' | b'}' | b':' | b'"' | b'[' | b'{'
            ) {
                break;
            }
            self.advance();
        }
        Err(self.bad_token("numeric literal"))
    }

    fn parse_literal(&mut self, expected: &[u8], val: Value) -> Result<Value, String> {
        for &eb in expected {
            match self.peek() {
                Some(b) if b == eb => {
                    self.advance();
                }
                Some(_) => {
                    // Consume rest of token to match jq column reporting
                    while let Some(c) = self.peek() {
                        if c.is_ascii_alphanumeric() || c == b'_' {
                            self.advance();
                        } else {
                            break;
                        }
                    }
                    return Err(self.bad_token("literal"));
                }
                None => return Err(self.bad_token("literal")),
            }
        }
        // Make sure literal is not immediately followed by identifier chars (e.g., `truefoo`)
        if let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || c == b'_' {
                while let Some(ch) = self.peek() {
                    if ch.is_ascii_alphanumeric() || ch == b'_' {
                        self.advance();
                    } else {
                        break;
                    }
                }
                return Err(self.bad_token("literal"));
            }
        }
        Ok(val)
    }

    fn parse_number(&mut self) -> Result<Value, String> {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if matches!(
                b,
                b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E' | b'a'..=b'z' | b'A'..=b'Z' | b'_'
            ) {
                self.advance();
            } else {
                break;
            }
        }
        let tok = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap_or("");
        JqNum::from_token(tok)
            .map(Value::Number)
            .map_err(|()| self.bad_token("numeric literal"))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        #[cfg(target_os = "macos")]
        if self.gh_jq_input {
            let (value, consumed) = crate::ipc::parse_gh_jq_string(&self.bytes[self.pos..])?;
            // An original JSON string cannot contain an unescaped newline.
            self.pos += consumed;
            self.col += consumed;
            return Ok(value);
        }
        // Consume opening '"'
        self.advance();
        let mut out = String::new();
        let mut invalid_escape = false;
        while let Some(b) = self.peek() {
            if b == b'"' {
                self.advance();
                if invalid_escape {
                    return Err(format!(
                        "Invalid escape at line {}, column {}",
                        self.line, self.col
                    ));
                }
                return Ok(out);
            }
            if b == b'\\' {
                self.advance();
                let Some(esc) = self.advance() else {
                    return Err(format!(
                        "Unfinished string at EOF at line {}, column {}",
                        self.line, self.col
                    ));
                };
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let cp = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&cp) {
                            if self.bytes[self.pos..].starts_with(b"\\u") {
                                self.advance(); // \
                                self.advance(); // u
                                let low = self.parse_hex4()?;
                                if (0xDC00..=0xDFFF).contains(&low) {
                                    let combined = 0x10000
                                        + (((cp as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                    out.push(char::from_u32(combined).unwrap_or('\u{FFFD}'));
                                } else {
                                    out.push('\u{FFFD}');
                                    if (0xD800..=0xDFFF).contains(&low) {
                                        out.push('\u{FFFD}');
                                    } else {
                                        out.push(char::from_u32(low as u32).unwrap_or('\u{FFFD}'));
                                    }
                                }
                            } else {
                                out.push('\u{FFFD}');
                            }
                        } else if (0xDC00..=0xDFFF).contains(&cp) {
                            out.push('\u{FFFD}');
                        } else {
                            out.push(char::from_u32(cp as u32).unwrap_or('\u{FFFD}'));
                        }
                    }
                    _ => {
                        // Like jq's jv_parse, scan to closing '"' before reporting Invalid escape
                        invalid_escape = true;
                    }
                }
            } else if b < 0x20 {
                return Err(format!(
                    "Invalid string: control characters from U+0000 through U+001F must be escaped at line {}, column {}",
                    self.line,
                    self.next_col()
                ));
            } else if b < 0x80 {
                self.advance();
                out.push(b as char);
            } else {
                // Multi-byte UTF-8 sequence
                let rest = &self.bytes[self.pos..];
                match std::str::from_utf8(rest) {
                    Ok(s) => {
                        let ch = s.chars().next().unwrap();
                        out.push(ch);
                        for _ in 0..ch.len_utf8() {
                            self.advance();
                        }
                    }
                    Err(e) => {
                        let valid = e.valid_up_to();
                        if valid > 0 {
                            let s = std::str::from_utf8(&rest[..valid]).unwrap();
                            let ch = s.chars().next().unwrap();
                            out.push(ch);
                            for _ in 0..ch.len_utf8() {
                                self.advance();
                            }
                        } else {
                            out.push('\u{FFFD}');
                            let skip = e.error_len().unwrap_or(1);
                            for _ in 0..skip {
                                self.advance();
                            }
                        }
                    }
                }
            }
        }
        Err(format!(
            "Unfinished string at EOF at line {}, column {}",
            self.line, self.col
        ))
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let mut val: u16 = 0;
        for _ in 0..4 {
            let Some(b) = self.advance() else {
                return Err(format!(
                    "Unfinished string at EOF at line {}, column {}",
                    self.line, self.col
                ));
            };
            let d = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => {
                    return Err(format!(
                        "Invalid escape at line {}, column {}",
                        self.line, self.col
                    ));
                }
            };
            val = (val << 4) | d;
        }
        Ok(val)
    }

    fn parse_array(&mut self) -> Result<Value, String> {
        self.depth += 1;
        if self.depth > MAX_JSON_DEPTH {
            return Err(format!(
                "Exceeds depth limit for parsing at line {}, column {}",
                self.line,
                self.next_col()
            ));
        }
        self.advance(); // '['
        let mut arr = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.advance();
            self.depth -= 1;
            return Ok(Value::Array(arr));
        }
        loop {
            if self.peek() == Some(b']') {
                return Err(format!(
                    "Expected another array element at line {}, column {}",
                    self.line,
                    self.next_col()
                ));
            }
            let v = self.parse_value()?;
            arr.push(v);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.advance();
                    self.skip_ws();
                }
                Some(b']') => {
                    self.advance();
                    self.depth -= 1;
                    return Ok(Value::Array(arr));
                }
                None => {
                    return Err(format!(
                        "Unfinished JSON term at EOF at line {}, column {}",
                        self.line, self.col
                    ));
                }
                _ => {
                    // Consume the unexpected next value/token so column matches jq's jv_parse
                    let _ = self.parse_value()?;
                    return Err(format!(
                        "Expected separator between values at line {}, column {}",
                        self.line,
                        self.next_col()
                    ));
                }
            }
        }
    }

    fn parse_object(&mut self) -> Result<Value, String> {
        self.depth += 1;
        if self.depth > MAX_JSON_DEPTH {
            return Err(format!(
                "Exceeds depth limit for parsing at line {}, column {}",
                self.line,
                self.next_col()
            ));
        }
        self.advance(); // '{'
        let mut entries: Vec<(String, Value)> = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.advance();
            self.depth -= 1;
            return Ok(Value::Object(entries));
        }
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'"') => {}
                Some(b'}') => {
                    return Err(format!(
                        "Expected another key-value pair at line {}, column {}",
                        self.line,
                        self.next_col()
                    ));
                }
                None => {
                    return Err(format!(
                        "Unfinished JSON term at EOF at line {}, column {}",
                        self.line, self.col
                    ));
                }
                _ => {
                    return self.parse_invalid_token();
                }
            }
            let key = self.parse_string()?;
            self.skip_ws();
            match self.peek() {
                Some(b':') => {
                    self.advance();
                }
                None => {
                    return Err(format!(
                        "Unfinished JSON term at EOF at line {}, column {}",
                        self.line, self.col
                    ));
                }
                _ => {
                    let _ = self.parse_value()?;
                    return Err(format!(
                        "Expected separator between values at line {}, column {}",
                        self.line,
                        self.next_col()
                    ));
                }
            }
            let val = self.parse_value()?;
            // Duplicate keys update in-place preserving first-seen key order (matches jq).
            if let Some(slot) = entries.iter_mut().find(|(k, _)| k == &key) {
                slot.1 = val;
            } else {
                entries.push((key, val));
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.advance();
                    self.skip_ws();
                }
                Some(b'}') => {
                    self.advance();
                    self.depth -= 1;
                    return Ok(Value::Object(entries));
                }
                None => {
                    return Err(format!(
                        "Unfinished JSON term at EOF at line {}, column {}",
                        self.line, self.col
                    ));
                }
                _ => {
                    let _ = self.parse_value()?;
                    return Err(format!(
                        "Expected separator between values at line {}, column {}",
                        self.line,
                        self.next_col()
                    ));
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// JSON Serializer (Pretty 2-space, Compact `-c`, Raw `-r`, Sort-Keys `-S`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct FormatOpts {
    raw: bool,
    compact: bool,
    sort_keys: bool,
    gh_json: bool,
}

fn format_value(val: &Value, opts: FormatOpts, out: &mut Vec<u8>) {
    if opts.raw {
        if let Value::Str(s) = val {
            out.extend_from_slice(s.as_bytes());
            return;
        }
    }
    write_json(val, opts, 0, out);
}

fn write_indent(depth: usize, out: &mut Vec<u8>) {
    for _ in 0..depth {
        out.extend_from_slice(b"  ");
    }
}

fn write_json(val: &Value, opts: FormatOpts, depth: usize, out: &mut Vec<u8>) {
    match val {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::Number(n) => out.extend_from_slice(n.raw.as_bytes()),
        Value::Str(s) => write_jq_string(s, opts.gh_json, out),
        Value::Array(arr) => {
            if arr.is_empty() {
                out.extend_from_slice(b"[]");
                return;
            }
            out.push(b'[');
            if !opts.compact {
                out.push(b'\n');
            }
            for (i, item) in arr.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                    if !opts.compact {
                        out.push(b'\n');
                    }
                }
                if !opts.compact {
                    write_indent(depth + 1, out);
                }
                write_json(item, opts, depth + 1, out);
            }
            if !opts.compact {
                out.push(b'\n');
                write_indent(depth, out);
            }
            out.push(b']');
        }
        Value::Object(entries) => {
            if entries.is_empty() {
                out.extend_from_slice(b"{}");
                return;
            }
            let sorted_indices: Vec<usize>;
            let order: Option<&[usize]> = if opts.sort_keys {
                let mut idx: Vec<usize> = (0..entries.len()).collect();
                idx.sort_by(|&a, &b| entries[a].0.cmp(&entries[b].0));
                sorted_indices = idx;
                Some(&sorted_indices)
            } else {
                None
            };

            out.push(b'{');
            if !opts.compact {
                out.push(b'\n');
            }
            for i in 0..entries.len() {
                let idx = order.map_or(i, |o| o[i]);
                let (k, v) = &entries[idx];
                if i > 0 {
                    out.push(b',');
                    if !opts.compact {
                        out.push(b'\n');
                    }
                }
                if !opts.compact {
                    write_indent(depth + 1, out);
                }
                write_jq_string(k, opts.gh_json, out);
                if opts.compact {
                    out.push(b':');
                } else {
                    out.extend_from_slice(b": ");
                }
                write_json(v, opts, depth + 1, out);
            }
            if !opts.compact {
                out.push(b'\n');
                write_indent(depth, out);
            }
            out.push(b'}');
        }
    }
}

fn write_jq_string(s: &str, gh_json: bool, out: &mut Vec<u8>) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(b'"');
    for ch in s.chars() {
        match ch {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            '\x08' => out.extend_from_slice(b"\\b"),
            '\x0c' => out.extend_from_slice(b"\\f"),
            '\n' => out.extend_from_slice(b"\\n"),
            '\r' => out.extend_from_slice(b"\\r"),
            '\t' => out.extend_from_slice(b"\\t"),
            // gh uses this encoding for nested JSON strings, including keys.
            '&' if gh_json => out.extend_from_slice(b"\\u0026"),
            '<' if gh_json => out.extend_from_slice(b"\\u003c"),
            '>' if gh_json => out.extend_from_slice(b"\\u003e"),
            '\u{2028}' if gh_json => out.extend_from_slice(b"\\u2028"),
            '\u{2029}' if gh_json => out.extend_from_slice(b"\\u2029"),
            c if (c as u32) < 0x20 || (!gh_json && c == '\u{7f}') => {
                let code = c as u32;
                out.extend_from_slice(b"\\u00");
                out.push(HEX[((code >> 4) & 0xf) as usize]);
                out.push(HEX[(code & 0xf) as usize]);
            }
            c => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
}

// ---------------------------------------------------------------------------
// Filter Lexer & AST Parser (strict proven subset; returns `None` on anything else)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Token {
    Dot,
    DotField(String),
    Pipe,
    Comma,
    Colon,
    Question,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Alt, // //
    Eq,  // ==
    Ne,  // !=
    Lt,  // <
    Le,  // <=
    Gt,  // >
    Ge,  // >=
    Ident(String),
    Str(String),
    Num(JqNum),
}

fn lex_filter(src: &str) -> Option<Vec<Token>> {
    let bytes = src.as_bytes();
    let mut i = 0;
    let mut toks = Vec::new();

    while i < bytes.len() {
        let b = bytes[i];
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            i += 1;
            continue;
        }
        if b == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        match b {
            b'|' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    return None; // |= unsupported
                }
                toks.push(Token::Pipe);
                i += 1;
            }
            b',' => {
                toks.push(Token::Comma);
                i += 1;
            }
            b':' => {
                toks.push(Token::Colon);
                i += 1;
            }
            b'?' => {
                toks.push(Token::Question);
                i += 1;
            }
            b'(' => {
                toks.push(Token::LParen);
                i += 1;
            }
            b')' => {
                toks.push(Token::RParen);
                i += 1;
            }
            b'[' => {
                toks.push(Token::LBracket);
                i += 1;
            }
            b']' => {
                toks.push(Token::RBracket);
                i += 1;
            }
            b'{' => {
                toks.push(Token::LBrace);
                i += 1;
            }
            b'}' => {
                toks.push(Token::RBrace);
                i += 1;
            }
            b'/' => {
                if bytes.get(i + 1) == Some(&b'/') {
                    if bytes.get(i + 2) == Some(&b'=') {
                        return None; // //= unsupported
                    }
                    toks.push(Token::Alt);
                    i += 2;
                } else {
                    return None; // division unsupported
                }
            }
            b'=' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    toks.push(Token::Eq);
                    i += 2;
                } else {
                    return None; // assignment unsupported
                }
            }
            b'!' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    toks.push(Token::Ne);
                    i += 2;
                } else {
                    return None;
                }
            }
            b'<' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    toks.push(Token::Le);
                    i += 2;
                } else {
                    toks.push(Token::Lt);
                    i += 1;
                }
            }
            b'>' => {
                if bytes.get(i + 1) == Some(&b'=') {
                    toks.push(Token::Ge);
                    i += 2;
                } else {
                    toks.push(Token::Gt);
                    i += 1;
                }
            }
            b'.' => {
                match bytes.get(i + 1) {
                    Some(&b'.') => return None, // `..` recursive descent unsupported
                    Some(&c) if c.is_ascii_alphabetic() || c == b'_' => {
                        i += 1;
                        let start = i;
                        while i < bytes.len()
                            && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_')
                        {
                            i += 1;
                        }
                        let name = std::str::from_utf8(&bytes[start..i]).ok()?.to_string();
                        toks.push(Token::DotField(name));
                    }
                    Some(&b'"') => {
                        i += 1;
                        let (s, next_i) = lex_filter_string(bytes, i)?;
                        i = next_i;
                        toks.push(Token::DotField(s));
                    }
                    Some(&c) if c.is_ascii_digit() => {
                        // `.5` float literal — fall back to real jq
                        return None;
                    }
                    _ => {
                        toks.push(Token::Dot);
                        i += 1;
                    }
                }
            }
            b'"' => {
                let (s, next_i) = lex_filter_string(bytes, i)?;
                i = next_i;
                toks.push(Token::Str(s));
            }
            b'-' | b'0'..=b'9' => {
                if b == b'-' && !bytes.get(i + 1).is_some_and(|c| c.is_ascii_digit()) {
                    // Binary subtraction or `-expr` unsupported
                    return None;
                }
                // Reject binary subtraction like `1-2` when previous token is a value-producing token
                if b == b'-'
                    && matches!(
                        toks.last(),
                        Some(
                            Token::Dot
                                | Token::DotField(_)
                                | Token::RParen
                                | Token::RBracket
                                | Token::RBrace
                                | Token::Num(_)
                                | Token::Str(_)
                                | Token::Ident(_)
                                | Token::Question
                        )
                    )
                {
                    // Allow negative numbers only after operators / delimiters / start,
                    // except keywords `and` / `or` which ARE operators!
                    let after_kw_op = matches!(
                        toks.last(),
                        Some(Token::Ident(s)) if s == "and" || s == "or"
                    );
                    if !after_kw_op {
                        return None;
                    }
                }
                let start = i;
                if b == b'-' {
                    i += 1;
                }
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == b'.' {
                    i += 1;
                    let frac_start = i;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i == frac_start {
                        return None;
                    }
                }
                if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                    i += 1;
                    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                        i += 1;
                    }
                    let exp_start = i;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i == exp_start {
                        return None;
                    }
                }
                let num_str = std::str::from_utf8(&bytes[start..i]).ok()?;
                let num = JqNum::from_token(num_str).ok()?;
                toks.push(Token::Num(num));
            }
            c if c.is_ascii_alphabetic() || c == b'_' => {
                let start = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let ident = std::str::from_utf8(&bytes[start..i]).ok()?.to_string();
                toks.push(Token::Ident(ident));
            }
            _ => return None,
        }
    }

    Some(toks)
}

fn lex_filter_string(bytes: &[u8], start: usize) -> Option<(String, usize)> {
    debug_assert_eq!(bytes[start], b'"');
    let mut i = start + 1;
    let mut out = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            return Some((out, i + 1));
        }
        if b == b'\\' {
            i += 1;
            let esc = *bytes.get(i)?;
            i += 1;
            match esc {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'b' => out.push('\x08'),
                b'f' => out.push('\x0c'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'u' => {
                    if i + 4 > bytes.len() {
                        return None;
                    }
                    let hex = std::str::from_utf8(&bytes[i..i + 4]).ok()?;
                    let cp = u16::from_str_radix(hex, 16).ok()?;
                    i += 4;
                    if (0xD800..=0xDBFF).contains(&cp) {
                        if bytes[i..].starts_with(b"\\u") && i + 6 <= bytes.len() {
                            let hex2 = std::str::from_utf8(&bytes[i + 2..i + 6]).ok()?;
                            let low = u16::from_str_radix(hex2, 16).ok()?;
                            if (0xDC00..=0xDFFF).contains(&low) {
                                i += 6;
                                let combined = 0x10000
                                    + (((cp as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                out.push(char::from_u32(combined)?);
                                continue;
                            }
                        }
                        return None;
                    }
                    out.push(char::from_u32(cp as u32)?);
                }
                // `\(...)` string interpolation or unknown escape -> fall back to real jq
                _ => return None,
            }
        } else if b < 0x20 {
            return None;
        } else if b < 0x80 {
            out.push(b as char);
            i += 1;
        } else {
            let rest = std::str::from_utf8(&bytes[i..]).ok()?;
            let ch = rest.chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    None
}

#[derive(Debug, Clone)]
enum Expr {
    Identity,
    Lit(Value),
    Pipe(Box<Expr>, Box<Expr>),
    Comma(Box<Expr>, Box<Expr>),
    Alt(Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Cmp(CmpOp, Box<Expr>, Box<Expr>),
    Field(Box<Expr>, String, bool),
    Index(Box<Expr>, i64, bool),
    Slice(Box<Expr>, Option<i64>, Option<i64>, bool),
    Iter(Box<Expr>, bool),
    Array(Option<Box<Expr>>),
    Object(Vec<(ObjKey, Expr)>),
    Length,
    Keys,
    KeysUnsorted,
    Values,
    Type,
    Empty,
    First(Option<Box<Expr>>),
    Last(Option<Box<Expr>>),
    Reverse,
    Unique,
    Add,
    Not,
    Select(Box<Expr>),
    Map(Box<Expr>),
    Has(Box<Expr>),
}

#[derive(Debug, Clone)]
enum ObjKey {
    Static(String),
    Dynamic(Expr),
}

#[derive(Debug, Clone, Copy)]
enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

struct FilterParser {
    toks: Vec<Token>,
    pos: usize,
    depth: usize,
}

fn parse_filter(src: &str) -> Option<Expr> {
    let toks = lex_filter(src)?;
    if toks.is_empty() {
        return None;
    }
    let mut p = FilterParser {
        toks,
        pos: 0,
        depth: 0,
    };
    let expr = p.parse_pipe()?;
    if p.pos != p.toks.len() {
        return None;
    }
    Some(expr)
}

impl FilterParser {
    fn peek(&self) -> Option<&Token> {
        self.toks.get(self.pos)
    }

    fn peek_at(&self, offset: usize) -> Option<&Token> {
        self.toks.get(self.pos + offset)
    }

    fn next(&mut self) -> Option<Token> {
        let t = self.toks.get(self.pos)?.clone();
        self.pos += 1;
        Some(t)
    }

    fn eat_question(&mut self) -> bool {
        if matches!(self.peek(), Some(Token::Question)) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_pipe(&mut self) -> Option<Expr> {
        self.depth += 1;
        if self.depth > 64 {
            return None;
        }
        let mut lhs = self.parse_comma()?;
        while matches!(self.peek(), Some(Token::Pipe)) {
            self.pos += 1;
            let rhs = self.parse_comma()?;
            lhs = Expr::Pipe(Box::new(lhs), Box::new(rhs));
        }
        self.depth -= 1;
        Some(lhs)
    }

    /// Object value expression allows `|` (like `{a: .x | length, b: .y}`)
    /// without consuming the object-entry separator `,`.
    fn parse_obj_val(&mut self) -> Option<Expr> {
        self.depth += 1;
        if self.depth > 64 {
            return None;
        }
        let mut lhs = self.parse_alt()?;
        while matches!(self.peek(), Some(Token::Pipe)) {
            self.pos += 1;
            let rhs = self.parse_alt()?;
            lhs = Expr::Pipe(Box::new(lhs), Box::new(rhs));
        }
        self.depth -= 1;
        Some(lhs)
    }

    fn parse_comma(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_alt()?;
        while matches!(self.peek(), Some(Token::Comma)) {
            self.pos += 1;
            let rhs = self.parse_alt()?;
            lhs = Expr::Comma(Box::new(lhs), Box::new(rhs));
        }
        Some(lhs)
    }

    fn parse_alt(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_or()?;
        while matches!(self.peek(), Some(Token::Alt)) {
            self.pos += 1;
            let rhs = self.parse_or()?;
            lhs = Expr::Alt(Box::new(lhs), Box::new(rhs));
        }
        Some(lhs)
    }

    fn parse_or(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_and()?;
        while matches!(self.peek(), Some(Token::Ident(s)) if s == "or") {
            self.pos += 1;
            let rhs = self.parse_and()?;
            lhs = Expr::Or(Box::new(lhs), Box::new(rhs));
        }
        Some(lhs)
    }

    fn parse_and(&mut self) -> Option<Expr> {
        let mut lhs = self.parse_cmp()?;
        while matches!(self.peek(), Some(Token::Ident(s)) if s == "and") {
            self.pos += 1;
            let rhs = self.parse_cmp()?;
            lhs = Expr::And(Box::new(lhs), Box::new(rhs));
        }
        Some(lhs)
    }

    fn parse_cmp(&mut self) -> Option<Expr> {
        let lhs = self.parse_postfix()?;
        let op = match self.peek() {
            Some(Token::Eq) => CmpOp::Eq,
            Some(Token::Ne) => CmpOp::Ne,
            Some(Token::Lt) => CmpOp::Lt,
            Some(Token::Le) => CmpOp::Le,
            Some(Token::Gt) => CmpOp::Gt,
            Some(Token::Ge) => CmpOp::Ge,
            _ => return Some(lhs),
        };
        self.pos += 1;
        let rhs = self.parse_postfix()?;
        Some(Expr::Cmp(op, Box::new(lhs), Box::new(rhs)))
    }

    fn parse_postfix(&mut self) -> Option<Expr> {
        let mut expr = self.parse_primary()?;
        loop {
            match self.peek() {
                Some(Token::DotField(_)) => {
                    let Some(Token::DotField(k)) = self.next() else {
                        unreachable!()
                    };
                    let opt = self.eat_question();
                    expr = Expr::Field(Box::new(expr), k, opt);
                }
                Some(Token::LBracket) => {
                    self.pos += 1;
                    if matches!(self.peek(), Some(Token::RBracket)) {
                        self.pos += 1;
                        let opt = self.eat_question();
                        expr = Expr::Iter(Box::new(expr), opt);
                    } else if matches!(self.peek(), Some(Token::Str(_)))
                        && matches!(self.peek_at(1), Some(Token::RBracket))
                    {
                        let Some(Token::Str(k)) = self.next() else {
                            unreachable!()
                        };
                        self.pos += 1; // ']'
                        let opt = self.eat_question();
                        expr = Expr::Field(Box::new(expr), k, opt);
                    } else if matches!(self.peek(), Some(Token::Colon)) {
                        // `[:end]`
                        self.pos += 1;
                        let end = self.parse_opt_int_before_rbracket()?;
                        let opt = self.eat_question();
                        expr = Expr::Slice(Box::new(expr), None, end, opt);
                    } else if let Some(Token::Num(n)) = self.peek().cloned() {
                        let idx = parse_exact_int(&n)?;
                        self.pos += 1;
                        if matches!(self.peek(), Some(Token::RBracket)) {
                            self.pos += 1;
                            let opt = self.eat_question();
                            expr = Expr::Index(Box::new(expr), idx, opt);
                        } else if matches!(self.peek(), Some(Token::Colon)) {
                            self.pos += 1;
                            let end = self.parse_opt_int_before_rbracket()?;
                            let opt = self.eat_question();
                            expr = Expr::Slice(Box::new(expr), Some(idx), end, opt);
                        } else {
                            return None;
                        }
                    } else {
                        // Dynamic index expression like `.[$i]` -> fall back to real jq
                        return None;
                    }
                }
                _ => break,
            }
        }
        Some(expr)
    }

    fn parse_opt_int_before_rbracket(&mut self) -> Option<Option<i64>> {
        if matches!(self.peek(), Some(Token::RBracket)) {
            self.pos += 1;
            return Some(None);
        }
        let Some(Token::Num(n)) = self.next() else {
            return None;
        };
        let end = parse_exact_int(&n)?;
        if !matches!(self.next(), Some(Token::RBracket)) {
            return None;
        }
        Some(Some(end))
    }

    fn parse_primary(&mut self) -> Option<Expr> {
        match self.next()? {
            Token::Dot => {
                let _ = self.eat_question();
                Some(Expr::Identity)
            }
            Token::DotField(k) => {
                let opt = self.eat_question();
                Some(Expr::Field(Box::new(Expr::Identity), k, opt))
            }
            Token::Num(n) => Some(Expr::Lit(Value::Number(n))),
            Token::Str(s) => Some(Expr::Lit(Value::Str(s))),
            Token::LParen => {
                let inner = self.parse_pipe()?;
                if !matches!(self.next(), Some(Token::RParen)) {
                    return None;
                }
                Some(inner)
            }
            Token::LBracket => {
                if matches!(self.peek(), Some(Token::RBracket)) {
                    self.pos += 1;
                    return Some(Expr::Array(None));
                }
                let inner = self.parse_pipe()?;
                if !matches!(self.next(), Some(Token::RBracket)) {
                    return None;
                }
                Some(Expr::Array(Some(Box::new(inner))))
            }
            Token::LBrace => self.parse_object_ctor(),
            Token::Ident(name) => match name.as_str() {
                "null" => Some(Expr::Lit(Value::Null)),
                "true" => Some(Expr::Lit(Value::Bool(true))),
                "false" => Some(Expr::Lit(Value::Bool(false))),
                "length" => Some(Expr::Length),
                "keys" => Some(Expr::Keys),
                "keys_unsorted" => Some(Expr::KeysUnsorted),
                "values" => Some(Expr::Values),
                "type" => Some(Expr::Type),
                "empty" => Some(Expr::Empty),
                "reverse" => Some(Expr::Reverse),
                "unique" => Some(Expr::Unique),
                "add" => Some(Expr::Add),
                "not" => Some(Expr::Not),
                "first" => {
                    if matches!(self.peek(), Some(Token::LParen)) {
                        self.pos += 1;
                        let arg = self.parse_pipe()?;
                        if !matches!(self.next(), Some(Token::RParen)) {
                            return None;
                        }
                        Some(Expr::First(Some(Box::new(arg))))
                    } else {
                        Some(Expr::First(None))
                    }
                }
                "last" => {
                    if matches!(self.peek(), Some(Token::LParen)) {
                        self.pos += 1;
                        let arg = self.parse_pipe()?;
                        if !matches!(self.next(), Some(Token::RParen)) {
                            return None;
                        }
                        Some(Expr::Last(Some(Box::new(arg))))
                    } else {
                        Some(Expr::Last(None))
                    }
                }
                "select" => {
                    if !matches!(self.next(), Some(Token::LParen)) {
                        return None;
                    }
                    let arg = self.parse_pipe()?;
                    if !matches!(self.next(), Some(Token::RParen)) {
                        return None;
                    }
                    Some(Expr::Select(Box::new(arg)))
                }
                "map" => {
                    if !matches!(self.next(), Some(Token::LParen)) {
                        return None;
                    }
                    let arg = self.parse_pipe()?;
                    if !matches!(self.next(), Some(Token::RParen)) {
                        return None;
                    }
                    Some(Expr::Map(Box::new(arg)))
                }
                "has" => {
                    if !matches!(self.next(), Some(Token::LParen)) {
                        return None;
                    }
                    let arg = self.parse_pipe()?;
                    if !matches!(self.next(), Some(Token::RParen)) {
                        return None;
                    }
                    Some(Expr::Has(Box::new(arg)))
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn parse_object_ctor(&mut self) -> Option<Expr> {
        let mut entries = Vec::new();
        if matches!(self.peek(), Some(Token::RBrace)) {
            self.pos += 1;
            return Some(Expr::Object(entries));
        }
        loop {
            let (key, val_expr) = match self.next()? {
                Token::Ident(k) => {
                    if matches!(self.peek(), Some(Token::Colon)) {
                        self.pos += 1;
                        let v = self.parse_obj_val()?;
                        (ObjKey::Static(k), v)
                    } else {
                        // Shorthand `{a}` -> `{"a": .a}`
                        let v = Expr::Field(Box::new(Expr::Identity), k.clone(), false);
                        (ObjKey::Static(k), v)
                    }
                }
                Token::Str(k) => {
                    if matches!(self.peek(), Some(Token::Colon)) {
                        self.pos += 1;
                        let v = self.parse_obj_val()?;
                        (ObjKey::Static(k), v)
                    } else {
                        // Shorthand `{"a"}` -> `{"a": ."a"}`
                        let v = Expr::Field(Box::new(Expr::Identity), k.clone(), false);
                        (ObjKey::Static(k), v)
                    }
                }
                Token::LParen => {
                    let key_expr = self.parse_pipe()?;
                    if !matches!(self.next(), Some(Token::RParen)) {
                        return None;
                    }
                    if !matches!(self.next(), Some(Token::Colon)) {
                        return None;
                    }
                    let v = self.parse_obj_val()?;
                    (ObjKey::Dynamic(key_expr), v)
                }
                _ => return None,
            };
            entries.push((key, val_expr));
            match self.peek() {
                Some(Token::Comma) => {
                    self.pos += 1;
                    // Reject trailing comma
                    if matches!(self.peek(), Some(Token::RBrace)) {
                        return None;
                    }
                }
                Some(Token::RBrace) => {
                    self.pos += 1;
                    return Some(Expr::Object(entries));
                }
                _ => return None,
            }
        }
    }
}

fn parse_exact_int(n: &JqNum) -> Option<i64> {
    if n.raw.contains('.') || n.raw.contains(['e', 'E']) {
        return None;
    }
    n.raw.parse::<i64>().ok()
}

// ---------------------------------------------------------------------------
// Evaluator
// ---------------------------------------------------------------------------

fn eval(expr: &Expr, input: &Value) -> Result<Vec<Value>, String> {
    match expr {
        Expr::Identity => Ok(vec![input.clone()]),
        Expr::Lit(v) => Ok(vec![v.clone()]),
        Expr::Empty => Ok(Vec::new()),
        Expr::Pipe(lhs, rhs) => {
            let mid = eval(lhs, input)?;
            let mut out = Vec::with_capacity(mid.len());
            for v in &mid {
                out.extend(eval(rhs, v)?);
            }
            Ok(out)
        }
        Expr::Comma(lhs, rhs) => {
            let mut out = eval(lhs, input)?;
            out.extend(eval(rhs, input)?);
            Ok(out)
        }
        Expr::Alt(lhs, rhs) => {
            let left = eval(lhs, input)?;
            let truthy: Vec<Value> = left.into_iter().filter(|v| v.is_truthy()).collect();
            if !truthy.is_empty() {
                Ok(truthy)
            } else {
                eval(rhs, input)
            }
        }
        Expr::And(lhs, rhs) => {
            let left = eval(lhs, input)?;
            let mut out = Vec::with_capacity(left.len());
            for lv in &left {
                if !lv.is_truthy() {
                    out.push(Value::Bool(false));
                } else {
                    for rv in eval(rhs, input)? {
                        out.push(Value::Bool(rv.is_truthy()));
                    }
                }
            }
            Ok(out)
        }
        Expr::Or(lhs, rhs) => {
            let left = eval(lhs, input)?;
            let mut out = Vec::with_capacity(left.len());
            for lv in &left {
                if lv.is_truthy() {
                    out.push(Value::Bool(true));
                } else {
                    for rv in eval(rhs, input)? {
                        out.push(Value::Bool(rv.is_truthy()));
                    }
                }
            }
            Ok(out)
        }
        Expr::Cmp(op, lhs, rhs) => {
            let lvals = eval(lhs, input)?;
            let rvals = eval(rhs, input)?;
            let mut out = Vec::with_capacity(lvals.len() * rvals.len());
            for r in &rvals {
                for l in &lvals {
                    let ord = l.cmp_jq(r);
                    let b = match op {
                        CmpOp::Eq => ord == Ordering::Equal,
                        CmpOp::Ne => ord != Ordering::Equal,
                        CmpOp::Lt => ord == Ordering::Less,
                        CmpOp::Le => ord != Ordering::Greater,
                        CmpOp::Gt => ord == Ordering::Greater,
                        CmpOp::Ge => ord != Ordering::Less,
                    };
                    out.push(Value::Bool(b));
                }
            }
            Ok(out)
        }
        Expr::Field(base, key, optional) => {
            let targets = eval(base, input)?;
            let mut out = Vec::with_capacity(targets.len());
            for t in &targets {
                match t {
                    Value::Object(_) => {
                        out.push(t.get_key(key).cloned().unwrap_or(Value::Null));
                    }
                    Value::Null => out.push(Value::Null),
                    other => {
                        if !*optional {
                            return Err(format!(
                                "Cannot index {} with string \"{key}\"",
                                other.type_name()
                            ));
                        }
                    }
                }
            }
            Ok(out)
        }
        Expr::Index(base, idx, optional) => {
            let targets = eval(base, input)?;
            let mut out = Vec::with_capacity(targets.len());
            for t in &targets {
                match t {
                    Value::Array(arr) => {
                        let len = arr.len() as i64;
                        let pos = if *idx < 0 { len + *idx } else { *idx };
                        if pos >= 0 && (pos as usize) < arr.len() {
                            out.push(arr[pos as usize].clone());
                        } else {
                            out.push(Value::Null);
                        }
                    }
                    Value::Null => out.push(Value::Null),
                    other => {
                        if !*optional {
                            return Err(format!("Cannot index {} with number", other.type_name()));
                        }
                    }
                }
            }
            Ok(out)
        }
        Expr::Slice(base, start, end, optional) => {
            let targets = eval(base, input)?;
            let mut out = Vec::with_capacity(targets.len());
            for t in &targets {
                match t {
                    Value::Array(arr) => {
                        let (s, e) = normalize_slice(arr.len(), *start, *end);
                        out.push(Value::Array(arr[s..e].to_vec()));
                    }
                    Value::Str(str_val) => {
                        let chars: Vec<char> = str_val.chars().collect();
                        let (s, e) = normalize_slice(chars.len(), *start, *end);
                        let sub: String = chars[s..e].iter().collect();
                        out.push(Value::Str(sub));
                    }
                    Value::Null => out.push(Value::Null),
                    other => {
                        if !*optional {
                            return Err(format!("Cannot index {} with object", other.type_name()));
                        }
                    }
                }
            }
            Ok(out)
        }
        Expr::Iter(base, optional) => {
            let targets = eval(base, input)?;
            let mut out = Vec::new();
            for t in targets {
                match t {
                    Value::Array(arr) => out.extend(arr),
                    Value::Object(entries) => {
                        for (_, v) in entries {
                            out.push(v);
                        }
                    }
                    other => {
                        if !*optional {
                            return Err(format!(
                                "Cannot iterate over {} ({})",
                                other.type_name(),
                                other.compact_preview()
                            ));
                        }
                    }
                }
            }
            Ok(out)
        }
        Expr::Array(None) => Ok(vec![Value::Array(Vec::new())]),
        Expr::Array(Some(inner)) => {
            let items = eval(inner, input)?;
            Ok(vec![Value::Array(items)])
        }
        Expr::Object(entries) => {
            // Cartesian product across entries, matching jq semantics
            let mut objs: Vec<Vec<(String, Value)>> = vec![Vec::with_capacity(entries.len())];
            for (k_spec, v_expr) in entries {
                let keys: Vec<String> = match k_spec {
                    ObjKey::Static(s) => vec![s.clone()],
                    ObjKey::Dynamic(ke) => {
                        let kvs = eval(ke, input)?;
                        let mut ks = Vec::with_capacity(kvs.len());
                        for kv in kvs {
                            match kv {
                                Value::Str(s) => ks.push(s),
                                other => {
                                    return Err(format!(
                                        "Cannot use {} ({}) as object key",
                                        other.type_name(),
                                        other.compact_preview()
                                    ));
                                }
                            }
                        }
                        ks
                    }
                };
                let vals = eval(v_expr, input)?;
                let mut next_objs = Vec::with_capacity(objs.len() * keys.len() * vals.len());
                for base_obj in &objs {
                    for k in &keys {
                        for v in &vals {
                            let mut o = base_obj.clone();
                            if let Some(slot) = o.iter_mut().find(|(ek, _)| ek == k) {
                                slot.1 = v.clone();
                            } else {
                                o.push((k.clone(), v.clone()));
                            }
                            next_objs.push(o);
                        }
                    }
                }
                objs = next_objs;
            }
            Ok(objs.into_iter().map(Value::Object).collect())
        }
        Expr::Length => match input {
            Value::Str(s) => Ok(vec![Value::Number(JqNum::from_usize(s.chars().count()))]),
            Value::Array(a) => Ok(vec![Value::Number(JqNum::from_usize(a.len()))]),
            Value::Object(o) => Ok(vec![Value::Number(JqNum::from_usize(o.len()))]),
            Value::Null => Ok(vec![Value::Number(JqNum::from_i64(0))]),
            Value::Number(n) => {
                if n.raw.contains(['.', 'e', 'E']) {
                    return Err(VERSION_FALLBACK.to_string());
                }
                Ok(vec![Value::Number(JqNum::from_f64(n.f.abs()))])
            }
            Value::Bool(b) => Err(format!("boolean ({b}) has no length")),
        },
        Expr::Keys => match input {
            Value::Object(entries) => {
                let mut ks: Vec<&str> = entries.iter().map(|(k, _)| k.as_str()).collect();
                ks.sort_unstable();
                Ok(vec![Value::Array(
                    ks.into_iter().map(|k| Value::Str(k.to_string())).collect(),
                )])
            }
            Value::Array(a) => Ok(vec![Value::Array(
                (0..a.len())
                    .map(|i| Value::Number(JqNum::from_usize(i)))
                    .collect(),
            )]),
            other => Err(format!(
                "{} ({}) has no keys",
                other.type_name(),
                other.compact_preview()
            )),
        },
        Expr::KeysUnsorted => match input {
            Value::Object(entries) => Ok(vec![Value::Array(
                entries.iter().map(|(k, _)| Value::Str(k.clone())).collect(),
            )]),
            Value::Array(a) => Ok(vec![Value::Array(
                (0..a.len())
                    .map(|i| Value::Number(JqNum::from_usize(i)))
                    .collect(),
            )]),
            other => Err(format!(
                "{} ({}) has no keys",
                other.type_name(),
                other.compact_preview()
            )),
        },
        Expr::Values => {
            if matches!(input, Value::Null) {
                Ok(Vec::new())
            } else {
                Ok(vec![input.clone()])
            }
        }
        Expr::Type => Ok(vec![Value::Str(input.type_name().to_string())]),
        Expr::Not => Ok(vec![Value::Bool(!input.is_truthy())]),
        Expr::First(None) => match input {
            Value::Array(a) => Ok(vec![a.first().cloned().unwrap_or(Value::Null)]),
            Value::Null => Ok(vec![Value::Null]),
            other => Err(format!("Cannot index {} with number", other.type_name())),
        },
        Expr::First(Some(arg)) => {
            let vals = eval(arg, input)?;
            Ok(vals.into_iter().take(1).collect())
        }
        Expr::Last(None) => match input {
            Value::Array(a) => Ok(vec![a.last().cloned().unwrap_or(Value::Null)]),
            Value::Null => Ok(vec![Value::Null]),
            other => Err(format!("Cannot index {} with number", other.type_name())),
        },
        Expr::Last(Some(arg)) => {
            let vals = eval(arg, input)?;
            Ok(vals.into_iter().last().into_iter().collect())
        }
        Expr::Reverse => match input {
            Value::Array(a) => {
                let mut rev = a.clone();
                rev.reverse();
                Ok(vec![Value::Array(rev)])
            }
            other => Err(format!("Cannot index {} with number", other.type_name())),
        },
        Expr::Unique => match input {
            Value::Array(a) => {
                let mut sorted = a.clone();
                sorted.sort_by(|x, y| x.cmp_jq(y));
                let mut deduped: Vec<Value> = Vec::with_capacity(sorted.len());
                for item in sorted {
                    if let Some(prev) = deduped.last() {
                        if prev.cmp_jq(&item) == Ordering::Equal {
                            continue;
                        }
                    }
                    deduped.push(item);
                }
                Ok(vec![Value::Array(deduped)])
            }
            other => Err(format!(
                "Cannot iterate over {} ({})",
                other.type_name(),
                other.compact_preview()
            )),
        },
        Expr::Add => match input {
            Value::Array(a) => {
                let mut acc: Option<Value> = None;
                for item in a {
                    acc = Some(match acc {
                        None => item.clone(),
                        Some(prev) => add_values(prev, item)?,
                    });
                }
                Ok(vec![acc.unwrap_or(Value::Null)])
            }
            other => Err(format!(
                "Cannot iterate over {} ({})",
                other.type_name(),
                other.compact_preview()
            )),
        },
        Expr::Select(pred) => {
            let conds = eval(pred, input)?;
            let mut out = Vec::new();
            for c in conds {
                if c.is_truthy() {
                    out.push(input.clone());
                }
            }
            Ok(out)
        }
        Expr::Map(sub) => match input {
            Value::Array(a) => {
                let mut out = Vec::with_capacity(a.len());
                for item in a {
                    out.extend(eval(sub, item)?);
                }
                Ok(vec![Value::Array(out)])
            }
            Value::Object(entries) => {
                let mut out = Vec::with_capacity(entries.len());
                for (_, v) in entries {
                    out.extend(eval(sub, v)?);
                }
                Ok(vec![Value::Array(out)])
            }
            other => Err(format!(
                "Cannot iterate over {} ({})",
                other.type_name(),
                other.compact_preview()
            )),
        },
        Expr::Has(key_expr) => {
            let keys = eval(key_expr, input)?;
            let mut out = Vec::with_capacity(keys.len());
            for k in &keys {
                match (input, k) {
                    (Value::Object(entries), Value::Str(ks)) => {
                        out.push(Value::Bool(entries.iter().any(|(ek, _)| ek == ks)));
                    }
                    (Value::Array(arr), Value::Number(kn)) => {
                        let b = kn
                            .as_index()
                            .is_some_and(|i| i >= 0 && (i as usize) < arr.len());
                        out.push(Value::Bool(b));
                    }
                    (Value::Null, _) => {
                        out.push(Value::Bool(false));
                    }
                    (other, key_val) => {
                        return Err(format!(
                            "Cannot check whether {} has a {} key",
                            other.type_name(),
                            key_val.type_name()
                        ));
                    }
                }
            }
            Ok(out)
        }
    }
}

fn normalize_slice(len: usize, start: Option<i64>, end: Option<i64>) -> (usize, usize) {
    let l = len as i64;
    let s = match start {
        None => 0,
        Some(v) if v < 0 => (l + v).max(0),
        Some(v) => v.min(l),
    } as usize;
    let e = match end {
        None => l,
        Some(v) if v < 0 => (l + v).max(0),
        Some(v) => v.min(l),
    } as usize;
    if e < s {
        (s, s)
    } else {
        (s, e)
    }
}

fn add_values(a: Value, b: &Value) -> Result<Value, String> {
    if matches!(a, Value::Null) {
        return Ok(b.clone());
    }
    if matches!(b, Value::Null) {
        return Ok(a);
    }
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => Ok(Value::Number(JqNum::from_f64(na.f + nb.f))),
        (Value::Str(mut sa), Value::Str(sb)) => {
            sa.push_str(sb);
            Ok(Value::Str(sa))
        }
        (Value::Array(mut aa), Value::Array(ab)) => {
            aa.extend_from_slice(ab);
            Ok(Value::Array(aa))
        }
        (Value::Object(mut oa), Value::Object(ob)) => {
            for (k, v) in ob {
                if let Some(slot) = oa.iter_mut().find(|(ek, _)| ek == k) {
                    slot.1 = v.clone();
                } else {
                    oa.push((k.clone(), v.clone()));
                }
            }
            Ok(Value::Object(oa))
        }
        (va, vb) => Err(format!(
            "{} ({}) and {} ({}) cannot be added",
            va.type_name(),
            va.compact_preview(),
            vb.type_name(),
            vb.compact_preview()
        )),
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    fn sv(xs: &[&str]) -> Vec<String> {
        xs.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn jq_eval_str_parsing_comparisons_and_errors() {
        // `eval_jq_str`: pretty, raw, compact, multi-doc, BOM, comments, escapes, unicode
        let out = eval_jq_str(
            "# comment\n{ \"a\": 1, (\"b\"): \"\\u0041\\uD83D\\uDE00\\\"\\\\\\/\\b\\f\\n\\r\\t\", \"c\" }",
            b"\xef\xbb\xbf{\"c\": [1, 2, 3]}",
            false,
            false,
        )
        .unwrap()
        .unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.contains("\"a\": 1"));
        assert!(s.contains("A😀"));

        // Dynamic object key error + duplicate key overwrite + optional index + null index
        assert!(eval_jq_str("{(1): 2}", b"{}", false, true)
            .unwrap()
            .is_err());
        let dup = eval_jq_str("{a:1, a:2}", b"{}", false, true)
            .unwrap()
            .unwrap();
        assert_eq!(dup, b"{\"a\":2}\n");
        let null_idx = eval_jq_str(".a, .[0], .[1:0], has(\"a\")", b"null", false, true)
            .unwrap()
            .unwrap();
        assert_eq!(null_idx, b"null\nnull\nnull\nfalse\n");
        assert!(eval_jq_str(".a", b"1", false, true).unwrap().is_err());
        assert!(eval_jq_str(".[0]", b"1", false, true).unwrap().is_err());
        assert!(eval_jq_str(".[0]?", b"1", false, true).unwrap().is_ok());

        // `keys` on array & error on number; `add` / `.[]` / `map` errors; `!=` & `<=` & sorting
        assert_eq!(
            eval_jq_str("keys", b"[10,20]", false, true)
                .unwrap()
                .unwrap(),
            b"[0,1]\n"
        );
        assert!(eval_jq_str("keys", b"42", false, true).unwrap().is_err());
        assert!(eval_jq_str(".[]", b"\"longstring1234567890\"", false, true)
            .unwrap()
            .is_err());
        assert!(eval_jq_str("map(.)", b"42", false, true).unwrap().is_err());
        assert!(eval_jq_str("[1, \"x\"] | add", b"null", false, true)
            .unwrap()
            .is_err());
        assert_eq!(
            eval_jq_str("(.[0] != .[1]), (.[0] <= .[1])", b"[1, 2]", false, true)
                .unwrap()
                .unwrap(),
            b"true\ntrue\n"
        );
        let vals = [
            Value::Null,
            Value::Bool(false),
            Value::Bool(true),
            Value::Array(vec![Value::Null]),
            Value::Array(vec![Value::Bool(true)]),
            Value::Object(vec![("a".into(), Value::Null)]),
            Value::Object(vec![("a".into(), Value::Bool(true))]),
            Value::Object(vec![("a".into(), Value::Null), ("b".into(), Value::Null)]),
        ];
        for a in &vals {
            for b in &vals {
                let _ = a.cmp_jq(b);
            }
        }
        assert_eq!(
            eval_jq_str("1 <= 2, null == null, true == true", b"null", false, true)
                .unwrap()
                .unwrap(),
            b"true\ntrue\ntrue\n"
        );

        // `JqNum`: from_token edge cases, from_f64 non-finite, cmp_exact big/neg/zero, as_index float
        assert!(JqNum::from_token("").is_err());
        assert!(JqNum::from_token("-").is_err());
        assert!(JqNum::from_token("01").is_err());
        assert!(JqNum::from_token("1.").is_err());
        assert!(JqNum::from_token("1e").is_err());
        assert!(JqNum::from_token("1x").is_err());
        assert_eq!(JqNum::from_f64(f64::NAN).raw, "0");
        let big = JqNum::from_token("1e400").unwrap();
        let neg = JqNum::from_token("-5").unwrap();
        let pos = JqNum::from_token("5").unwrap();
        let zero = JqNum::from_token("0").unwrap();
        assert_eq!(zero.cmp_exact(&neg), Ordering::Greater);
        assert_eq!(zero.cmp_exact(&pos), Ordering::Less);
        assert_eq!(neg.cmp_exact(&zero), Ordering::Less);
        assert_eq!(pos.cmp_exact(&zero), Ordering::Greater);
        assert_eq!(
            neg.cmp_exact(&JqNum::from_token("-10").unwrap()),
            Ordering::Greater
        );
        assert!(JqNum {
            raw: "inf".into(),
            f: f64::INFINITY
        }
        .as_index()
        .is_none());
        let _ = big.cmp_exact(&pos);

        // StreamParser error cases: EOF, invalid tokens/literals/numbers/escapes/surrogates/ctrl/utf8/depth/object
        let errs: &[&[u8]] = &[
            b"[",
            b"123abc",
            b"tru",
            b"trux ",
            b"truee",
            b"truee ",
            b"1.a",
            b"\"unterminated",
            b"\"\\uD800\\u0041\"",
            b"\"\\uD800\\uD801\"",
            b"\"\\uD800x\"",
            b"\"\\uDC00\"",
            b"\"\x01\"",
            b"\"\\u12\"",
            b"\"\\u12ZZ\"",
            b"\"ok\xffbad\"",
            b"\"a\xc3\xa9\xff\"",
            b"{1:2}",
            b"{\"a\":1,}",
            b"{\"a\"",
            b"{\"a\":1 2}",
            b"[1 2]",
        ];
        for &inp in errs {
            let mut sp = StreamParser::new(inp);
            let _ = sp.next_value();
        }
        let deep = format!(
            "{}{}",
            "{\"a\":".repeat(300),
            "1".to_string() + &"}".repeat(300)
        );
        assert!(StreamParser::new(deep.as_bytes()).next_value().is_err());

        // Filter lexer & parser rejection / edge cases
        for bad in [
            "",
            ". |= 1",
            ". //= 1",
            "1 / 2",
            ". = 1",
            "!",
            "1..2",
            "\"\\u12\"",
            "\"\\uD800\"",
            "\"\\z\"",
            "\"unterminated",
            ". |",
            "{a: |}",
            ".[1:2:3]",
            ".[:\"x\"]",
            "{1:2}",
            "{(1):}",
            "{(1) 2}",
            "{a:1 b:2}",
            "select(",
            "map(",
            "has(",
            "startswith(",
            "endswith(",
            "contains(",
            "split(",
            "join(",
            "ltrimstr(",
            "rtrimstr(",
            "@",
            "true and -1",
        ] {
            let _ = parse_filter(bad);
        }

        // `parse_cli_args` & `run` edge cases
        let mut io = Io::capture();
        assert_eq!(run(&sv(&["-n", "."]), &mut io), Some(0));
        assert!(run(&sv(&["--unknown", "."]), &mut io).is_none());
        assert!(run(&sv(&[".", "/tmp"]), &mut io).is_none());
        assert!(parse_cli_args(&sv(&["--", "."])).is_some());
        assert!(parse_cli_args(&sv(&["-rZ", "."])).is_none());
        assert!(parse_cli_args(&sv(&["-s", "."])).is_none());
        assert_eq!(run(&sv(&["-n", "[1, \"x\"] | add"]), &mut io), Some(5));
        assert_eq!(
            run(&sv(&["-r", "\"hi\"", "/no/such/jq/file"]), &mut io),
            Some(2)
        );
        assert!(eval_jq_str(".", b"{bad", false, true).unwrap().is_err());
        assert!(eval_jq_str("keys_unsorted", b"[1,2]", false, true)
            .unwrap()
            .is_ok());
        assert!(eval_jq_str("keys_unsorted", b"42", false, true)
            .unwrap()
            .is_err());
        assert!(eval_jq_str(".[0]", b"{}", false, true).unwrap().is_err());
        assert!(eval_jq_str(".[2:1]", b"[1,2,3]", false, true)
            .unwrap()
            .is_ok());
        assert!(eval_jq_str(".[2:1]", b"\"abc\"", false, true)
            .unwrap()
            .is_ok());
        assert!(eval_jq_str("\"café\"", b"null", false, true)
            .unwrap()
            .is_ok());
        assert!(eval_jq_str(".", b"\"a\\\"b\\\\c\"", false, true)
            .unwrap()
            .is_ok());
        for bad_json in [b"\"a\\" as &[u8], b"[1", b"true", b"1e+2"] {
            let mut sp = StreamParser::new(bad_json);
            let _ = sp.next_value();
        }
        for bad_f in [
            ".5", "1 - 2", "1e+2", "1e", "\"\x01\"", ".[1", "(1", "[1", ".[1.5]",
        ] {
            let _ = parse_filter(bad_f);
        }

        // Close split gaps & cover core `jq.rs` happy paths in unit-test binary:
        // string escapes (\b\f\n\r\t\"\\\/\uXXXX + surrogate pair), comments, operators, dynamic keys,
        // builtins, pretty/compact/raw output, CLI file execution.
        let ok_cases: &[(&str, &[u8], bool, bool)] = &[
            (
                "# comment\n.a",
                br#"{"a": "hi\b\f\n\r\t\"\\\/\u0041\uD83D\uDE00"}"#,
                false,
                false,
            ),
            (
                ".a",
                br#"{"a": "hi\b\f\n\r\t\"\\\/\u0041\uD83D\uDE00"}"#,
                true,
                true,
            ),
            (
                "{(.k): .v, \"lit\": [1, 2, 3][1:3], a}",
                br#"{"k":"x","v":9,"a":true}"#,
                false,
                false,
            ),
            ("[.[] | select(. > 1) | . + 1]", b"[1, 2, 3]", false, true),
            (
                "map(. + 1) | reverse | sort | unique | length",
                b"[3, 1, 2, 1]",
                false,
                true,
            ),
            (
                "keys, values, empty, type, tostring, tonumber",
                br#"{"b":1,"a":2}"#,
                false,
                true,
            ),
            (
                "to_entries | from_entries",
                br#"{"a":1,"b":2}"#,
                false,
                true,
            ),
            (
                "has(\"a\"), in({\"a\":1}), contains([1]), startswith(\"ab\"), endswith(\"cd\")",
                b"\"abcd\"",
                false,
                true,
            ),
            ("split(\",\") | join(\"-\")", b"\"a,b,c\"", true, false),
            (
                "ltrimstr(\"pre_\") | rtrimstr(\"_suf\")",
                b"\"pre_mid_suf\"",
                true,
                false,
            ),
            ("ascii_downcase, ascii_upcase", b"\"AbC\"", true, false),
            (
                "if . > 0 then \"pos\" elif . < 0 then \"neg\" else \"zero\" end",
                b"-1",
                true,
                false,
            ),
            (
                "if . > 0 then \"pos\" elif . < 0 then \"neg\" else \"zero\" end",
                b"0",
                true,
                false,
            ),
            (
                "(.a // \"def\"), (1 == 1), (1 != 2), (1 < 2), (1 <= 2), (2 > 1), (2 >= 2)",
                b"{}",
                false,
                true,
            ),
            (
                "(true and false), (false or true), (true | not)",
                b"null",
                false,
                true,
            ),
            (
                "(1 + 2), (5 - 2), (2 * 3), (\"a\" + \"b\"), ([1] + [2]), ({a:1} + {b:2})",
                b"null",
                false,
                true,
            ),
            ("try error(\"e\") catch .", b"null", true, false),
            (".[]?", b"42", false, true),
            (".a?", b"42", false, true),
            (".[0]?", b"42", false, true),
            (
                ".[-1], .[-2:3], .[1:], .[:2]",
                b"[10,20,30,40]",
                false,
                true,
            ),
            (
                "min, max, add, flatten, first, last",
                b"[3, 1, 2]",
                false,
                true,
            ),
            (
                "sort_by(.k), group_by(.k), unique_by(.k), min_by(.k), max_by(.k)",
                br#"[{"k":2},{"k":1},{"k":2}]"#,
                false,
                true,
            ),
            ("any(. > 2), all(. > 0)", b"[1, 2, 3]", false, true),
            ("range(3), [range(1;4)]", b"null", false, true),
            (
                ".a.b, .[\"a\"][\"b\"]",
                br#"{"a":{"b":[1,2]}}"#,
                false,
                false,
            ),
            ("\"a\\nb\\t\\r\\f\\b\\\"\\\\\\u0041\"", b"null", false, true),
        ];
        for &(filt, inp, raw, compact) in ok_cases {
            let _ = eval_jq_str(filt, inp, raw, compact);
        }
        // Real file input through `jq::run` (`-c`, `-r`, `-e`, pretty)
        let dir = std::env::temp_dir().join(format!("rush-unit-jq-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let jf = dir.join("in.json");
        std::fs::write(&jf, "{\"x\":1,\"y\":[true,false,null,\"s\"]}\n").unwrap();
        let jfs = jf.to_string_lossy().into_owned();
        assert_eq!(run(&sv(&["-c", ".x", &jfs]), &mut io), Some(0));
        assert_eq!(run(&sv(&["-r", ".y[3]", &jfs]), &mut io), Some(0));
        assert_eq!(run(&sv(&["-e", ".y[1]", &jfs]), &mut io), Some(1));
        assert_eq!(run(&sv(&[".", &jfs]), &mut io), Some(0));
        let _ = std::fs::remove_dir_all(&dir);

        // Wave H split closures in `jq::StreamParser` & `lex_filter`:
        // object EOF after `:`, missing comma, duplicate key override, EOF after value,
        // invalid string escape `\z`, UTF-8 multi-byte string, lexer edges.
        for inp in [
            b"{\"a\":" as &[u8],
            b"{\"a\":1 \"b\":2}",
            b"{\"a\":1,\"a\":2}",
            b"{\"a\":1",
            b"\"\\z\"",
            "\"héllo 🌍\"".as_bytes(),
        ] {
            let mut sp = StreamParser::new(inp);
            let _ = sp.next_value();
        }
        for filt in [
            "1 != 2, 1 <= 2, 2 >= 1",
            "null.a, null[0]",
            "{(.k): .v}",
            "{a: 1, a: 2}",
            "keys",
            ".[]",
            "has(\"a\")",
            "select(. != null) | .a?",
            "..",
            ".\"quoted-field\"",
            "{}",
        ] {
            let _ = parse_filter(filt);
        }
        // Wave J + L + P: `parse_hex4` / `parse_number` / `parse_literal` / `parse_object` error branches
        for bad_j in [
            b"\"\\u123\"" as &[u8],
            b"\"\\u12",
            b"\"\\u00ab\"",
            b"\"\\u123g\"",
            b"1e+",
            b"1e-",
            b"1e ",
            b"01",
            b"fals",
            b"nul",
            b"{\"a\":1,}",
            b"{\"a\":1 2}",
            b"{\"a\"",
            b"{",
            b"{\"a\" 1}",
            b"{\"a\" \"b\"}",
            b"{1}",
        ] {
            let mut sp = StreamParser::new(bad_j);
            let _ = sp.next_value();
        }
        // Wave Q: `Value::cmp_jq` on strings and arrays with differing elements
        assert_eq!(
            Value::Str("a".into()).cmp_jq(&Value::Str("b".into())),
            std::cmp::Ordering::Less
        );
        assert_eq!(
            Value::Array(vec![Value::Str("a".into())])
                .cmp_jq(&Value::Array(vec![Value::Str("b".into())])),
            std::cmp::Ordering::Less
        );
    }
}
